// 阅读区域内的代码和表格操作。弹窗只渲染内容，不再次注册正文、批注或操作入口。
import { CopyIcon, Maximize2Icon, WrapTextIcon } from "lucide-react";
import {
  type ReactNode,
  type RefObject,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { toast } from "sonner";
import {
  CodeBlock,
  extractTableDataFromElement,
  tableDataToMarkdown,
  tableDataToTSV,
  useIsCodeFenceIncomplete,
} from "streamdown";
import { IconButton } from "@/components/common/icon-button";
import { MarkdownReading } from "@/components/common/markdown-reader";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import { resolveLang } from "@/lib/highlight";
import { t, useT } from "@/lib/i18n";
import { applyTableColumnMinWidths } from "@/lib/table-layout";

const PREVIEW_LINES = 24;

export async function copyReadingText(text: string) {
  try {
    await navigator.clipboard.writeText(text);
    toast.success(t("th.copied"));
  } catch {
    toast.error(t("md.copy_failed"));
  }
}

function ExpandBlock({
  label,
  actions,
  children,
}: {
  label: string;
  actions: ReactNode;
  children: ReactNode;
}) {
  return (
    <Dialog>
      <DialogTrigger asChild>
        <IconButton label={label} size="xs">
          <Maximize2Icon />
        </IconButton>
      </DialogTrigger>
      <DialogContent
        aria-describedby={undefined}
        className="flex h-[calc(100dvh-2rem)] w-[calc(100vw-2rem)] flex-col gap-3 p-4 sm:max-w-none"
      >
        <div className="flex shrink-0 flex-wrap items-center gap-1 pr-9">
          <DialogTitle className="mr-auto text-title">{label}</DialogTitle>
          {actions}
        </div>
        <div className="moc-prose moc-block-preview min-h-0 flex-1 overflow-auto overscroll-contain">
          {children}
        </div>
      </DialogContent>
    </Dialog>
  );
}

/** 渲染器在围栏内容末尾补一个换行；去掉它，保留用户输入的其余空白行。 */
export function readableCode(children: ReactNode, className?: string) {
  if (
    typeof children !== "string" ||
    /\blanguage-(?:mermaid|widget|sketch|diff|patch)\b/i.test(className ?? "")
  )
    return null;
  return children.replace(/\n$/, "");
}

export function ReadingCode({ code, language }: { code: string; language?: string }) {
  const incomplete = useIsCodeFenceIncomplete();
  // 没有对应语法时插件不回传新 token，直接渲染源码，避免流式追加后保留上一帧。
  const syntax = resolveLang(language);
  const render = (source: string) =>
    syntax ? (
      <CodeBlock code={source} language={syntax} isIncomplete={incomplete} lineNumbers={false} />
    ) : (
      <div data-streamdown="code-block" dir="ltr">
        <pre data-streamdown="code-block-body" className="overflow-x-auto">
          <code>{source}</code>
        </pre>
      </div>
    );
  const t = useT();
  const reader = useContext(MarkdownReading);
  const ref = useRef<HTMLDivElement>(null);
  const [key, setKey] = useState("");
  useLayoutEffect(() => {
    if (ref.current && reader) setKey(reader.codeKey(ref.current));
  }, [reader]);
  const { lines, preview } = useMemo(() => {
    let lines = 1;
    let end = code.length;
    for (let i = code.indexOf("\n"); i >= 0; i = code.indexOf("\n", i + 1)) {
      if (lines === PREVIEW_LINES) end = i;
      lines++;
    }
    return { lines, preview: code.slice(0, end) };
  }, [code]);
  if (!reader) return render(code);
  const expanded = reader.flags.has(key);
  const wrap = reader.flags.has(`wrap:${key}`);
  const controls = (
    <>
      <IconButton
        label={t("fe.wrap")}
        size="xs"
        active={wrap}
        onClick={() => reader.change(`wrap:${key}`)}
      >
        <WrapTextIcon />
      </IconButton>
      <IconButton label={t("msg.copy_code")} size="xs" onClick={() => void copyReadingText(code)}>
        <CopyIcon />
      </IconButton>
    </>
  );
  return (
    <div ref={ref} data-md-code="" data-wrap={wrap}>
      <div className="sticky top-1 z-10 flex h-0 justify-end pr-1">
        <div data-md-actions="" className="flex h-fit items-center rounded-lg bg-code p-0.5">
          {controls}
          <ExpandBlock label={t("md.expand_code")} actions={controls}>
            <div data-md-code="" data-wrap={wrap}>
              {render(code)}
            </div>
          </ExpandBlock>
        </div>
      </div>
      {render(expanded ? code : preview)}
      {lines > PREVIEW_LINES && (
        <Button
          type="button"
          variant="ghost"
          size="xs"
          data-md-actions=""
          className="w-full text-muted-foreground"
          aria-expanded={expanded}
          onClick={() => {
            const node = ref.current;
            reader.change(key);
            if (expanded && node) reader.keepStart(node);
          }}
        >
          {expanded ? t("th.collapse") : t("md.show_lines", { n: lines })}
        </Button>
      )}
    </div>
  );
}

export function TableReader({
  tableRef,
  children,
}: {
  tableRef: RefObject<HTMLTableElement | null>;
  children: ReactNode;
}) {
  const t = useT();
  const [wide, setWide] = useState(false);
  // 悬浮展开按钮不参与文档流排版，推迟到绘制后的 useEffect 再测宽，避免提交期触发同步回流。
  useEffect(() => {
    const table = tableRef.current;
    const viewport = table?.parentElement;
    if (!table || !viewport) return;
    const measure = () =>
      setWide(viewport.clientWidth > 0 && viewport.scrollWidth > viewport.clientWidth + 1);
    const observer = typeof ResizeObserver !== "undefined" ? new ResizeObserver(measure) : null;
    observer?.observe(table);
    observer?.observe(viewport);
    measure();
    return () => observer?.disconnect();
  }, [tableRef]);
  if (!wide) return null;
  const copy = (markdown: boolean) => {
    if (!tableRef.current) return;
    const data = extractTableDataFromElement(tableRef.current);
    void copyReadingText(markdown ? tableDataToMarkdown(data) : tableDataToTSV(data));
  };
  return (
    <div data-md-actions="" className="absolute top-0 right-0 z-10 rounded-md bg-background">
      <ExpandBlock
        label={t("md.expand_table")}
        actions={
          <>
            <Button size="xs" variant="ghost" onClick={() => copy(true)}>
              {t("pr.copy_md")}
            </Button>
            <Button size="xs" variant="ghost" onClick={() => copy(false)}>
              {t("md.copy_tsv")}
            </Button>
          </>
        }
      >
        <table
          data-streamdown="table"
          ref={(table) => {
            if (table) applyTableColumnMinWidths(table);
          }}
        >
          {children}
        </table>
      </ExpandBlock>
    </div>
  );
}
