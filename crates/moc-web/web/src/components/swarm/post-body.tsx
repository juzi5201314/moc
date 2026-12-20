// 蜂群帖子、简报与目标的轻量安全富文本与折叠原语（零 dangerouslySetInnerHTML）：
// 支持围栏代码块、标题、中文【段标】、引用块、有序/无序列表、行内 `code`、**加粗**、@成员/@#频道 与可点击的 #seq 引用。

import { Fragment, type ReactNode, useLayoutEffect, useRef, useState } from "react";
import { Badge } from "@/components/ui/badge";
import { useT } from "@/lib/i18n";
import { cn } from "@/lib/utils";

/** 帖子头部已展示 `→ @recipients` 时，剥离正文开头的重复点名前缀。 */
export function stripLeadingMentions(text: string): string {
  const rest = text.replace(/^(\s*@#?[\p{L}\p{N}_.-]+[,:]?)+\s*/u, "");
  return rest || text;
}

const LEADING_EVIDENCE_TAG_RE = /^\[(done|review|risk|blocked|user|stall)\]\s*/;

/** 剥离帖子开头的 @点名 与 [done]/[review] 等证据标签并压平为单行摘要，保留正文本身。 */
export function cleanPostSnippet(text: string, maxChars = 160): string {
  let rest = stripLeadingMentions(text.trim());
  const tagMatch = rest.match(LEADING_EVIDENCE_TAG_RE);
  if (tagMatch) {
    rest = stripLeadingMentions(rest.slice(tagMatch[0].length).trim());
  }
  const clean = plainPreview(rest, maxChars);
  return clean || plainPreview(text, maxChars);
}

/** 将多行/Markdown 文本压平为单行纯文本摘要（用于列表副标题、线程卡片与悬浮提示）。 */
export function plainPreview(text: string, maxChars = 240): string {
  const flat = text
    .replace(/```[^\n]*\n?([\s\S]*?)```/g, " $1 ")
    .replace(/^\s{0,3}(?:#{1,6}\s+|>\s+|(?:[-*]|\d+\.)\s+)/gm, "")
    .replace(/\*\*([^*\n]+)\*\*/g, "$1")
    .replace(/`([^`\n]+)`/g, "$1")
    .replace(/\s+/g, " ")
    .trim();
  if (!flat || flat.length <= maxChars) return flat;
  return `${flat.slice(0, Math.max(1, maxChars - 1)).trimEnd()}…`;
}

/** 剥离成员名后紧跟的括号内说明：若后方仍有正文则剥离整个括号段，否则仅解包外层括号避免丢空。 */
function stripLeadingParenNote(text: string): string {
  const open = text[0];
  if (open !== "(" && open !== "（") return text;
  let depth = 0;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (ch === "(" || ch === "（") {
      depth++;
    } else if (ch === ")" || ch === "）") {
      depth--;
      if (depth === 0) {
        const after = text
          .slice(i + 1)
          .replace(/^[\s:：,，;；。.\-–—]+/, "")
          .trim();
        return after || text.slice(1, i).trim();
      }
    }
  }
  return text.slice(1).trim();
}

/** 仅在括号外按句末标点切取首句，支持无空格中文句号/分号且不误切路径或括号内分号。 */
function firstSentence(text: string): string {
  let depth = 0;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (ch === "(" || ch === "（" || ch === "[" || ch === "【" || ch === "{") {
      depth++;
      continue;
    }
    if (ch === ")" || ch === "）" || ch === "]" || ch === "】" || ch === "}") {
      if (depth > 0) depth--;
      continue;
    }
    if (depth > 0) continue;
    if (ch === "。" || ch === "！" || ch === "？" || ch === "；") {
      return text.slice(0, i).trim();
    }
    if (ch === "." || ch === "!" || ch === "?" || ch === ";") {
      const next = text[i + 1];
      if (!next || /\s/.test(next)) {
        return text.slice(0, i).trim();
      }
    }
  }
  return text.trim();
}

/** 从成员短任务标题或长简报中提取清晰的一句话标题，去掉前缀样板、括号内误切与冗长路径。 */
export function memberTaskTitle(
  member: { name: string; task_title?: string | null; brief: string },
  maxChars = 76,
): string {
  const explicit = member.task_title?.trim();
  if (explicit) return explicit;
  const raw = member.brief.trim();
  if (!raw) return "";
  // 跳过开头的纯工作区环境说明行（如 "工作区 /repo/app..."），取第一句业务目标。
  const lines = raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
  const picked =
    lines.find((line) => !/^(?:工作区|workspace)\s+[/~]/i.test(line)) ?? lines[0] ?? "";
  let clean = plainPreview(picked, 320)
    .replace(/^【[^】]{1,24}】\s*/, "")
    .replace(/^@\S+[\s,:：]+/, "")
    .replace(
      /^(?:you\s+(?:are|own|handle|drive|run|lead|manage)|your\s+(?:role|job|task|assignment|goal|focus)\s+is(?:\s+to)?|assignment|role|task|你负责|负责)\s*[:：]?\s*/i,
      "",
    );
  // 若简报开头重复成员名（如 "renderer: ..." 或 "verifier-sim（只读...）"），去掉冗余前缀。
  const escaped = member.name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  clean = clean.replace(
    new RegExp(`^@?${escaped}(?![\\w-])\\s*(?:[:：,，–—-]\\s*|(?=[（(]))`, "i"),
    "",
  );
  clean = stripLeadingParenNote(clean);
  const firstClause = firstSentence(clean) || clean;
  if (firstClause.length <= maxChars) return firstClause.replace(/[。.]$/, "");
  const cut = firstClause
    .slice(0, Math.max(1, maxChars - 1))
    .trimEnd()
    .replace(/[（([【\-/·]+$/, "")
    .trimEnd();
  return `${cut || firstClause.slice(0, Math.max(1, maxChars - 1))}…`;
}

const SHORT_TIME_FMT = new Intl.DateTimeFormat(undefined, {
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});
const DAY_TIME_FMT = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});

/** 极简发帖时刻：当日仅显 HH:MM（不带秒），跨日附短日期。 */
export function shortClock(ms: number): string {
  const date = new Date(ms);
  const now = new Date();
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  return (sameDay ? SHORT_TIME_FMT : DAY_TIME_FMT).format(date);
}

/** 估算视觉宽度（全角/CJK 计 2，其余计 1），避免中文短字符串在窄栏下漏判溢出。 */
function visualLength(text: string): number {
  let width = 0;
  for (let i = 0; i < text.length; i++) {
    width += text.charCodeAt(i) > 0x7f ? 2 : 1;
  }
  return width;
}

function estimateLong(text: string, maxLines: number, charBudget: number): boolean {
  const trimmed = text.trim();
  if (!trimmed) return false;
  if (visualLength(trimmed) > charBudget) return true;
  let lines = 1;
  for (let i = 0; i < trimmed.length; i++) {
    if (trimmed.charCodeAt(i) === 10) {
      lines++;
      if (lines > maxLines) return true;
    }
  }
  return false;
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

/** 单段行内引用渲染：用于紧凑文本。不传 jump 时渲染纯展示胶囊避免嵌套按钮。 */
export function CitedText({ text, jump }: { text: string; jump?: (seq: number) => void }) {
  return <>{renderInline(text, jump, "c")}</>;
}

const SECTION_LABEL_RE = /^(【[^】\n]{1,36}】)\s*(.*)$/;

function renderLine(line: string, jump?: (seq: number) => void, keyPrefix = ""): ReactNode {
  const section = line.match(SECTION_LABEL_RE);
  if (section) {
    return (
      <>
        <strong className="font-semibold text-foreground">{section[1]}</strong>
        {section[2] ? <> {renderInline(section[2], jump, `${keyPrefix}s`)}</> : null}
      </>
    );
  }
  return renderInline(line, jump, keyPrefix);
}

type Block =
  | { kind: "code"; text: string }
  | { kind: "heading"; text: string }
  | { kind: "quote"; lines: string[] }
  | { kind: "list"; ordered: boolean; items: string[] }
  | { kind: "para"; lines: string[] };

function parseBlocks(src: string): Block[] {
  const lines = src.replace(/\r\n/g, "\n").split("\n");
  const blocks: Block[] = [];
  let inCode = false;
  let codeLines: string[] = [];
  let listOrdered = false;
  let listItems: string[] = [];
  let quoteLines: string[] = [];
  let paraLines: string[] = [];

  const flushList = () => {
    if (listItems.length) {
      blocks.push({ kind: "list", ordered: listOrdered, items: listItems });
      listItems = [];
    }
  };
  const flushQuote = () => {
    if (quoteLines.length) {
      blocks.push({ kind: "quote", lines: quoteLines });
      quoteLines = [];
    }
  };
  const flushPara = () => {
    if (paraLines.length) {
      blocks.push({ kind: "para", lines: paraLines });
      paraLines = [];
    }
  };
  const flushAll = () => {
    flushList();
    flushQuote();
    flushPara();
  };

  for (const line of lines) {
    if (line.trimStart().startsWith("```")) {
      if (inCode) {
        blocks.push({ kind: "code", text: codeLines.join("\n") });
        codeLines = [];
        inCode = false;
      } else {
        flushAll();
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
      flushAll();
      continue;
    }

    const heading = trimmed.match(/^#{1,4}\s+(.*)$/);
    if (heading) {
      flushAll();
      blocks.push({ kind: "heading", text: heading[1] });
      continue;
    }

    const quote = line.match(/^\s*>\s?(.*)$/);
    if (quote) {
      flushList();
      flushPara();
      quoteLines.push(quote[1]);
      continue;
    }

    const unordered = line.match(/^\s*[-*]\s+(.*)$/);
    const ordered = !unordered ? line.match(/^\s*\d+\.\s+(.*)$/) : null;
    if (unordered || ordered) {
      flushQuote();
      flushPara();
      const nextOrdered = Boolean(ordered);
      if (listItems.length && listOrdered !== nextOrdered) {
        flushList();
      }
      listOrdered = nextOrdered;
      listItems.push((unordered ?? ordered)?.[1] ?? "");
      continue;
    }

    flushList();
    flushQuote();
    // 识别中文结构化提示词常见段首标签（如【角色】【camera.js】），自动拆段提升可读性。
    if (paraLines.length > 0 && SECTION_LABEL_RE.test(trimmed)) {
      flushPara();
    }
    paraLines.push(line);
  }

  if (inCode && codeLines.length) {
    blocks.push({ kind: "code", text: codeLines.join("\n") });
  }
  flushAll();
  return blocks;
}

/** 帖子与简报轻量 Markdown 渲染器。 */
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
              className="overflow-x-auto rounded-xl bg-code px-3 py-2 font-mono text-xs leading-relaxed text-foreground"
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
        if (block.kind === "quote") {
          return (
            <blockquote
              key={key}
              className="border-l-2 border-border-strong pl-2.5 text-muted-foreground"
            >
              {block.lines.map((line, lIndex) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: 解析自静态正文，顺序稳定
                <Fragment key={lIndex}>
                  {lIndex > 0 && <br />}
                  {renderInline(line, jump, `${key}-${lIndex}`)}
                </Fragment>
              ))}
            </blockquote>
          );
        }
        if (block.kind === "list") {
          const Tag = block.ordered ? "ol" : "ul";
          return (
            <Tag
              key={key}
              className={cn(
                "space-y-1 pl-4 marker:text-text-tertiary",
                block.ordered ? "list-decimal" : "list-disc",
              )}
            >
              {block.items.map((item, liIndex) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: 解析自静态正文，顺序稳定
                <li key={liIndex}>{renderInline(item, jump, `${key}-${liIndex}`)}</li>
              ))}
            </Tag>
          );
        }
        return (
          <p key={key} className="whitespace-pre-wrap">
            {block.lines.map((line, lIndex) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: 解析自静态正文，顺序稳定
              <Fragment key={lIndex}>
                {lIndex > 0 && <br />}
                {renderLine(line, jump, `${key}-${lIndex}`)}
              </Fragment>
            ))}
          </p>
        );
      })}
    </div>
  );
}

/**
 * 可折叠富文本容器：同时结合真实 DOM 高度测量与 CJK 宽度启发式判断溢出，
 * 折叠态采用 CSS mask 渐隐（兼容任意浅/深色背景面），展开后展示完整排版内容。
 */
export function CollapsibleProse({
  text,
  jump,
  className,
  maxHeightClass = "max-h-24",
  maxLines = 4,
  charBudget = 240,
  expanded: controlledExpanded,
  onExpandedChange,
  onCollapsibleChange,
  hideToggle = false,
  expandLabel,
  collapseLabel,
  toggleClassName,
}: {
  text: string;
  jump?: (seq: number) => void;
  className?: string;
  maxHeightClass?: string;
  maxLines?: number;
  charBudget?: number;
  expanded?: boolean;
  onExpandedChange?: (next: boolean) => void;
  onCollapsibleChange?: (collapsible: boolean) => void;
  hideToggle?: boolean;
  expandLabel?: string;
  collapseLabel?: string;
  toggleClassName?: string;
}) {
  const t = useT();
  const [innerExpanded, setInnerExpanded] = useState(false);
  const expanded = controlledExpanded ?? innerExpanded;
  const setExpanded = onExpandedChange ?? setInnerExpanded;

  const heuristicLong = estimateLong(text, maxLines, charBudget);
  const [measuredOverflow, setMeasuredOverflow] = useState(false);
  const wrapRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);

  const collapsible = heuristicLong || measuredOverflow;

  // biome-ignore lint/correctness/useExhaustiveDependencies: 正文或高度限制变化时重测真实视觉溢出
  useLayoutEffect(() => {
    const wrap = wrapRef.current;
    const content = contentRef.current;
    if (!wrap || !content) {
      setMeasuredOverflow(false);
      return;
    }
    const measure = () => {
      if (expanded) return;
      const clientH = wrap.clientHeight;
      if (clientH > 0) {
        setMeasuredOverflow(content.scrollHeight > clientH + 2);
      }
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(content);
    observer.observe(wrap);
    return () => observer.disconnect();
  }, [text, expanded, maxHeightClass]);

  useLayoutEffect(() => {
    onCollapsibleChange?.(collapsible);
  }, [collapsible, onCollapsibleChange]);

  const clamped = collapsible && !expanded;

  return (
    <div className="flex min-w-0 flex-col">
      <div
        ref={wrapRef}
        className={cn(
          clamped && maxHeightClass,
          clamped &&
            "overflow-hidden [mask-image:linear-gradient(to_bottom,black_55%,transparent)]",
        )}
      >
        <div ref={contentRef}>
          <PostMarkdown text={text} jump={jump} className={className} />
        </div>
      </div>
      {collapsible && !hideToggle && (
        <button
          type="button"
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
          className={cn(
            "mt-1.5 self-start text-xs font-medium text-muted-foreground transition-colors hover:text-foreground",
            toggleClassName,
          )}
        >
          {expanded ? (collapseLabel ?? t("sw.shorten")) : (expandLabel ?? t("sw.expand"))}
        </button>
      )}
    </div>
  );
}

export type ParsedBriefPost = {
  group: string | null;
  brief: string;
  writes: string[];
  dependencies: string;
  acceptance: string;
};

/** 解析 Rust Debug 字符串数组（如 `["src/a.js", "src/b.js"]`），兼容 JSON 转义与空数组。 */
function parseDebugStringList(raw: string): string[] {
  const trimmed = raw.trim();
  if (!trimmed.startsWith("[") || !trimmed.endsWith("]")) return [];
  try {
    const parsed: unknown = JSON.parse(trimmed);
    if (Array.isArray(parsed) && parsed.every((item) => typeof item === "string")) {
      return parsed;
    }
  } catch {
    // 非标准 JSON 转义（极罕见）时退回提取带引号片段
  }
  const out: string[] = [];
  for (const match of trimmed.matchAll(/"((?:\\.|[^"\\])*)"/g)) {
    out.push(match[1].replace(/\\(["\\])/g, "$1"));
  }
  return out;
}

const LEGACY_BRIEF_MARKER = "\nWrite scope (not a lock): ";
const BRIEF_META_PREFIXES = ["\nWrite scope: ", "\nDependencies: ", "\nAcceptance: "] as const;
const EVIDENCE_HEAD_RE = /^\[(done|review|risk|blocked|user|stall)\]/;

/** 解析写入路径行：兼容旧版 Rust Debug 数组与新版逗号分隔路径。 */
function parseWritesLine(raw: string): string[] {
  const trimmed = raw.trim();
  if (!trimmed) return [];
  if (trimmed.startsWith("[") && trimmed.endsWith("]")) {
    return parseDebugStringList(trimmed);
  }
  return trimmed
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
}

/**
 * 识别内核在成员启动时自动发布的任务简报帖，同时兼容：
 * - 旧版：`@name [group] <brief>\nWrite scope (not a lock): [...]\nDependencies: ...\nAcceptance: ...`
 * - 新版：`@name <brief>\nWrite scope: a, b\nDependencies: ...\nAcceptance: ...`（各尾段按需出现）
 */
export function parseBriefPost(text: string): ParsedBriefPost | null {
  let markerIdx = text.indexOf(LEGACY_BRIEF_MARKER);
  let tail: string;

  if (markerIdx >= 0) {
    tail = `Write scope: ${text.slice(markerIdx + LEGACY_BRIEF_MARKER.length)}`;
  } else {
    if (!text.startsWith("@")) return null;
    const strippedHead = stripLeadingMentions(text);
    if (EVIDENCE_HEAD_RE.test(strippedHead)) return null;
    markerIdx = -1;
    for (const prefix of BRIEF_META_PREFIXES) {
      const idx = text.indexOf(prefix);
      if (idx >= 0 && (markerIdx < 0 || idx < markerIdx)) {
        markerIdx = idx;
      }
    }
    if (markerIdx < 0) return null;
    tail = text.slice(markerIdx + 1);
  }

  const head = stripLeadingMentions(text.slice(0, markerIdx).trim());

  let group: string | null = null;
  let brief = head;
  const groupMatch = head.match(/^\[([^\]\n]{0,40})\]\s*([\s\S]*)$/);
  if (groupMatch) {
    group = groupMatch[1].trim() || null;
    brief = groupMatch[2].trim();
  }

  const lines = tail.split("\n");
  let writes: string[] = [];
  let dependencies = "";
  let acceptance = "";
  let field: "dependencies" | "acceptance" | null = null;

  for (const line of lines) {
    if (line.startsWith("Write scope:")) {
      field = null;
      writes = parseWritesLine(line.slice("Write scope:".length));
    } else if (line.startsWith("Dependencies:")) {
      field = "dependencies";
      dependencies = line.slice("Dependencies:".length).trim();
    } else if (line.startsWith("Acceptance:")) {
      field = "acceptance";
      acceptance = line.slice("Acceptance:".length).trim();
    } else if (field === "dependencies") {
      dependencies = dependencies ? `${dependencies}\n${line}` : line;
    } else if (field === "acceptance") {
      acceptance = acceptance ? `${acceptance}\n${line}` : line;
    }
  }

  return {
    group,
    brief,
    writes,
    dependencies: dependencies.trim(),
    acceptance: acceptance.trim(),
  };
}

/** 结构化任务简报帖渲染：Board 列表默认折叠为紧凑摘要，展开后展示排版简报与路径胶囊。 */
export function BriefPostContent({
  parsed,
  jump,
  defaultExpanded = false,
}: {
  parsed: ParsedBriefPost;
  jump?: (seq: number) => void;
  defaultExpanded?: boolean;
}) {
  const t = useT();
  const [expanded, setExpanded] = useState(defaultExpanded);
  const [briefCollapsible, setBriefCollapsible] = useState(() =>
    estimateLong(parsed.brief, 3, 180),
  );
  const hasMeta =
    parsed.writes.length > 0 || Boolean(parsed.dependencies) || Boolean(parsed.acceptance);
  const canToggle = briefCollapsible || hasMeta;

  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-1.5 text-2xs">
        <Badge variant="secondary">{t("sw.brief")}</Badge>
        {parsed.group && (
          <span className="rounded-md bg-accent px-1.5 py-0.5 font-mono text-text-tertiary">
            {parsed.group}
          </span>
        )}
        {parsed.writes.length > 0 && (
          <span className="rounded-md bg-accent px-1.5 py-0.5 font-mono text-text-tertiary">
            {parsed.writes.length} {parsed.writes.length === 1 ? "path" : "paths"}
          </span>
        )}
        {canToggle && (
          <button
            type="button"
            aria-expanded={expanded}
            onClick={() => setExpanded((v) => !v)}
            className="ml-auto text-2xs font-medium text-muted-foreground transition-colors hover:text-foreground"
          >
            {t(expanded ? "sw.shorten" : "sw.expand_full")}
          </button>
        )}
      </div>

      {parsed.brief && (
        <CollapsibleProse
          text={parsed.brief}
          jump={jump}
          maxHeightClass="max-h-20"
          maxLines={3}
          charBudget={180}
          expanded={expanded}
          onExpandedChange={setExpanded}
          onCollapsibleChange={setBriefCollapsible}
          hideToggle
        />
      )}

      {expanded && hasMeta && (
        <div className="flex flex-col gap-1.5 border-t border-border-subtle pt-2 text-xs">
          {parsed.writes.length > 0 && (
            <div className="flex flex-wrap items-center gap-1">
              <span className="mr-1 text-2xs font-medium text-text-tertiary">{t("sw.writes")}</span>
              {parsed.writes.map((path) => (
                <code
                  key={path}
                  className="rounded-md bg-accent px-1.5 py-0.5 font-mono text-2xs text-foreground break-all"
                >
                  {path}
                </code>
              ))}
            </div>
          )}
          {parsed.dependencies && (
            <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
              <span className="text-2xs font-medium text-text-tertiary">
                {t("sw.dependencies")}
              </span>
              <span className="text-muted-foreground [overflow-wrap:anywhere]">
                <CitedText text={parsed.dependencies} jump={jump} />
              </span>
            </div>
          )}
          {parsed.acceptance && (
            <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
              <span className="text-2xs font-medium text-text-tertiary">{t("sw.acceptance")}</span>
              <span className="text-muted-foreground [overflow-wrap:anywhere]">
                <CitedText text={parsed.acceptance} jump={jump} />
              </span>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
