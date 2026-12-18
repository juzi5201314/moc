// 蜂群帖子与摘要的轻量安全富文本渲染（零 dangerouslySetInnerHTML）：
// 支持围栏代码块、标题、列表、行内 `code`、**加粗**、@成员/@#频道 与可点击的 #seq 引用。

import { Fragment, type ReactNode } from "react";
import { cn } from "@/lib/utils";

/** 帖子头部已展示 `→ @recipients` 时，剥离正文开头的重复点名前缀。 */
export function stripLeadingMentions(text: string): string {
  const rest = text.replace(/^(\s*@#?[\p{L}\p{N}_.-]+[,:]?)+\s*/u, "");
  return rest || text;
}

const TOKEN_RE =
  /(`[^`\n]+`|\*\*[^*\n]+\*\*|(?<![\p{L}\p{N}_-])(@#?[\p{L}\p{N}_-]+)(?![\p{L}\p{N}_-])|(?<![\p{L}\p{N}_&#/-])(#([1-9]\d{0,8}))(?![\p{L}\p{N}_-]))/gu;

function renderInline(text: string, jump?: (seq: number) => void, keyPrefix = ""): ReactNode[] {
  const nodes: ReactNode[] = [];
  let cursor = 0;
  let idx = 0;

  for (const match of text.matchAll(TOKEN_RE)) {
    const start = match.index ?? 0;
    const token = match[0];
    if (start > cursor) {
      nodes.push(text.slice(cursor, start));
    }

    const key = `${keyPrefix}-${idx++}`;
    if (token.startsWith("`") && token.endsWith("`") && token.length > 2) {
      nodes.push(
        <code
          key={key}
          className="rounded bg-[var(--inline-code-bg)] px-1 py-px font-mono text-xs text-foreground"
        >
          {token.slice(1, -1)}
        </code>,
      );
    } else if (token.startsWith("**") && token.endsWith("**") && token.length > 4) {
      nodes.push(
        <strong key={key} className="font-semibold text-foreground">
          {renderInline(token.slice(2, -2), jump, `${key}b`)}
        </strong>,
      );
    } else if (token.startsWith("@")) {
      nodes.push(
        <span
          key={key}
          className="rounded bg-accent px-1 py-px font-medium whitespace-nowrap text-foreground"
        >
          {token}
        </span>,
      );
    } else if (token.startsWith("#")) {
      const seq = Number(token.slice(1));
      if (jump && Number.isSafeInteger(seq) && seq > 0) {
        nodes.push(
          <button
            key={key}
            type="button"
            onClick={() => jump(seq)}
            className="rounded bg-brand/10 px-1 py-px font-mono text-xs font-medium whitespace-nowrap text-brand hover:underline"
          >
            {token}
          </button>,
        );
      } else {
        nodes.push(
          <span key={key} className="font-mono text-xs font-medium whitespace-nowrap text-brand">
            {token}
          </span>,
        );
      }
    } else {
      nodes.push(token);
    }

    cursor = start + token.length;
  }

  if (cursor < text.length) {
    nodes.push(text.slice(cursor));
  }
  return nodes;
}

/** 单段行内引用渲染：用于 Goal、证据、最近消息、讲解员摘要等紧凑文本。不传 jump 时渲染纯展示胶囊避免嵌套按钮。 */
export function CitedText({ text, jump }: { text: string; jump?: (seq: number) => void }) {
  return <>{renderInline(text, jump, "c")}</>;
}

type Block =
  | { kind: "code"; text: string }
  | { kind: "heading"; text: string }
  | { kind: "list"; items: string[] }
  | { kind: "para"; lines: string[] };

function parseBlocks(src: string): Block[] {
  const lines = src.replace(/\r\n/g, "\n").split("\n");
  const blocks: Block[] = [];
  let inCode = false;
  let codeLines: string[] = [];
  let listItems: string[] = [];
  let paraLines: string[] = [];

  const flushList = () => {
    if (listItems.length) {
      blocks.push({ kind: "list", items: listItems });
      listItems = [];
    }
  };
  const flushPara = () => {
    if (paraLines.length) {
      blocks.push({ kind: "para", lines: paraLines });
      paraLines = [];
    }
  };

  for (const line of lines) {
    if (line.trimStart().startsWith("```")) {
      if (inCode) {
        blocks.push({ kind: "code", text: codeLines.join("\n") });
        codeLines = [];
        inCode = false;
      } else {
        flushList();
        flushPara();
        inCode = true;
      }
      continue;
    }
    if (inCode) {
      codeLines.push(line);
      continue;
    }

    const trimmed = line.trim();
    if (!trimmed) {
      flushList();
      flushPara();
      continue;
    }

    const heading = trimmed.match(/^#{1,4}\s+(.*)$/);
    if (heading) {
      flushList();
      flushPara();
      blocks.push({ kind: "heading", text: heading[1] });
      continue;
    }

    const li = line.match(/^\s*(?:[-*]|\d+\.)\s+(.*)$/);
    if (li) {
      flushPara();
      listItems.push(li[1]);
      continue;
    }

    flushList();
    paraLines.push(line);
  }

  if (inCode && codeLines.length) {
    blocks.push({ kind: "code", text: codeLines.join("\n") });
  }
  flushList();
  flushPara();
  return blocks;
}

/** 帖子正文轻量 Markdown 渲染器。 */
export function PostMarkdown({
  text,
  jump,
  className,
}: {
  text: string;
  jump?: (seq: number) => void;
  className?: string;
}) {
  const blocks = parseBlocks(text);
  return (
    <div className={cn("space-y-1.5 text-ui leading-relaxed [overflow-wrap:anywhere]", className)}>
      {blocks.map((block, index) => {
        const key = `${block.kind}-${index}`;
        if (block.kind === "code") {
          return (
            <pre
              key={key}
              className="overflow-x-auto rounded-lg bg-background/70 px-3 py-2 font-mono text-xs leading-relaxed text-foreground ring-1 ring-inset ring-border-subtle"
            >
              <code>{block.text}</code>
            </pre>
          );
        }
        if (block.kind === "heading") {
          return (
            <p key={key} className="font-semibold text-foreground">
              {renderInline(block.text, jump, key)}
            </p>
          );
        }
        if (block.kind === "list") {
          return (
            <ul key={key} className="list-disc space-y-1 pl-4 marker:text-text-tertiary">
              {block.items.map((item, liIndex) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: 解析自静态正文，顺序稳定
                <li key={liIndex}>{renderInline(item, jump, `${key}-${liIndex}`)}</li>
              ))}
            </ul>
          );
        }
        return (
          <p key={key} className="whitespace-pre-wrap">
            {block.lines.map((line, lIndex) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: 解析自静态正文，顺序稳定
              <Fragment key={lIndex}>
                {lIndex > 0 && <br />}
                {renderInline(line, jump, `${key}-${lIndex}`)}
              </Fragment>
            ))}
          </p>
        );
      })}
    </div>
  );
}
