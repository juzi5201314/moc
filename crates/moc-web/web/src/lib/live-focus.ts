// 实时工作焦点推导：把当前活跃段的思考流与运行中工具投影为单行动态标题。
// 纯函数、无 DOM 与 React 依赖；没有明确来源时统一回退到默认 `Working`。

import { resolveToolArtifact } from "@/lib/artifacts";
import { t } from "@/lib/i18n";
import { grepTarget, parseArgs, toolDisplayName, toolHeadline } from "@/lib/tool-view";
import type { Block, ToolBlock } from "@/lib/transcript-model";
import { activityKind, activitySnippet, isStreamingReasoning } from "@/lib/turn";
import type { LiveProviderWait } from "@/protocol/types";

export type LiveFocus = {
  /** 标题行展示的单行文案。 */
  text: string;
  /**
   * 区分"离散状态切换"与"连续自然语言思考追加"：
   * - `discrete`：工具调用 / 思考小标题 / MCP 连接 / Working / Replying，切换时触发切词过渡；
   * - `stream`：无小标题的连续自然语言思考，同一思考块持续追加时原地向右平滑滚动。
   */
  mode: "discrete" | "stream";
  /** 动画过渡身份键：相同 key 不触发退场/入场重播。 */
  key: string;
  /** 是否为无具体来源时的默认回退态（`Working`），供前端做防闪烁宽限。 */
  fallback?: boolean;
  /** 告警等待态（自动重试、限流冷却、并发排队）：以 `text-warn` 区分于常规工作态。 */
  tone?: "warn";
};

/** 连续自然语言思考尾部采样窗口，限制每次流式增量的字符串清理为 O(1)。 */
const REASONING_TAIL_WINDOW = 320;
/** 独立标题行允许的最大字符数，避免把普通加粗长段落误判为小标题。 */
const MAX_HEADING_CHARS = 120;

const BOLD_LINE = /^\*\*([^*\n]+?)\*\*[:：.]?$/;
const UNDERLINE_BOLD_LINE = /^__([^_\n]+?)__[:：.]?$/;
const ATX_HEADING = /^#{1,6}\s+(.+?)\s*#*$/;

function cleanHeading(raw: string): string {
  return raw
    .replace(/\*\*|__|`/g, "")
    .replace(/\s+/g, " ")
    .trim()
    .replace(/[:：.]+$/, "")
    .trim();
}

/**
 * 从思考流中提取最后一个已闭合的 Markdown 小标题（如 `**Preparing prefix tests**` 或 `# ...`）。
 * 流式吐字尚未闭合时返回 `pendingHeading: true`，防止把半截 `**Prepa` 当成普通文本闪烁露出。
 */
export function extractReasoningHeading(text: string): {
  heading?: string;
  pendingHeading: boolean;
} {
  if (!text) return { pendingHeading: false };
  const lines = text.split(/\r?\n/);
  let inFence = false;
  let heading: string | undefined;

  for (let index = 0; index < lines.length; index++) {
    const line = lines[index].trim();
    if (!line) continue;
    if (line.startsWith("```") || line.startsWith("~~~")) {
      inFence = !inFence;
      continue;
    }
    if (inFence) continue;

    const bold = BOLD_LINE.exec(line) ?? UNDERLINE_BOLD_LINE.exec(line);
    if (bold) {
      const cleaned = cleanHeading(bold[1]);
      if (cleaned && cleaned.length <= MAX_HEADING_CHARS) heading = cleaned;
      continue;
    }

    // ATX 标题要求后面已经换行，确保流式输出完整后再切换，避免半截标题抖动。
    if (index < lines.length - 1) {
      const atx = ATX_HEADING.exec(line);
      if (atx) {
        const cleaned = cleanHeading(atx[1]);
        if (cleaned && cleaned.length <= MAX_HEADING_CHARS) heading = cleaned;
      }
    }
  }

  let pendingHeading = false;
  if (!inFence) {
    const lastLine = (lines.at(-1) ?? "").trim();
    if (lastLine.length > 0 && lastLine.length <= MAX_HEADING_CHARS) {
      const openBold =
        (lastLine.startsWith("**") && !BOLD_LINE.test(lastLine)) ||
        (lastLine.startsWith("__") && !UNDERLINE_BOLD_LINE.test(lastLine));
      const openAtx = ATX_HEADING.test(lastLine);
      pendingHeading = openBold || openAtx;
    }
  }

  return { heading, pendingHeading };
}

/**
 * 从无小标题的连续自然语言思考中提取单行尾部片段，供标题行横向贴右平滑滚动。
 */
export function extractReasoningTail(text: string): string {
  const trimmedEnd = text.trimEnd();
  if (!trimmedEnd) return "";
  let slice = trimmedEnd;
  if (slice.length > REASONING_TAIL_WINDOW) {
    slice = slice.slice(-REASONING_TAIL_WINDOW);
    // 尽量跳过截断处的半个拉丁单词，让左侧入口更干净。
    const firstSpace = slice.search(/\s/);
    if (firstSpace > 0 && firstSpace < 24 && /^[A-Za-z0-9_/-]/.test(slice)) {
      slice = slice.slice(firstSpace + 1);
    }
  }
  return slice
    .replace(/^\s*(?:#{1,6}\s+|>\s*|[-*+]\s+|\d+[.)]\s+)/gm, "")
    .replace(/\*\*|__|~~|`/g, "")
    .replace(/\s+/g, " ")
    .trim();
}

function str(args: Record<string, unknown>, key: string): string {
  const value = args[key];
  return typeof value === "string" ? value.trim() : "";
}

function strings(args: Record<string, unknown>, key: string): string[] {
  const value = args[key];
  return Array.isArray(value)
    ? value.filter((item): item is string => typeof item === "string" && item.trim().length > 0)
    : [];
}

function fileBaseName(raw: string): string {
  const clean = raw.trim().replace(/[\\/]+$/, "");
  return clean.split(/[\\/]/).pop() || clean;
}

function firstNonEmptyLine(raw: string): string {
  for (const line of raw.split(/\r?\n/)) {
    const compact = line.replace(/\s+/g, " ").trim();
    if (compact) return compact;
  }
  return "";
}

function clip(text: string, limit: number): string {
  const flat = text.replace(/\s+/g, " ").trim();
  return flat.length > limit ? `${flat.slice(0, limit)}…` : flat;
}

function displayUrl(url: string): string {
  try {
    const parsed = new URL(url);
    const path = parsed.pathname === "/" ? "" : parsed.pathname;
    return `${parsed.host}${path}`;
  } catch {
    return url;
  }
}

/** 读取流式预览中的目标参数与摘要字段。 */
function previewTarget(tool: ToolBlock): string {
  return tool.preview?.target.trim() ?? "";
}

function previewSummary(tool: ToolBlock): string {
  return tool.preview?.summary.trim() ?? "";
}

/** 把单个正在执行或生成参数的工具格式化为实时工作短语。 */
export function formatToolFocus(tool: ToolBlock): string | null {
  const args = parseArgs(tool.arguments);
  const pTarget = previewTarget(tool);
  const pSummary = previewSummary(tool);

  switch (tool.name) {
    case "bash": {
      const description = str(args, "description");
      if (description) return description;
      const command = firstNonEmptyLine(str(args, "command"));
      if (command) return `Running ${command}`;
      if (pSummary && pSummary !== pTarget) return pSummary;
      if (pTarget) return `Running ${firstNonEmptyLine(pTarget)}`;
      return t("doing.commands");
    }
    case "execute": {
      const description = str(args, "description");
      if (description) return description;
      if (pSummary) return pSummary;
      if (pTarget) return `Running ${firstNonEmptyLine(pTarget)}`;
      return t("doing.code");
    }
    case "read": {
      const artifact = resolveToolArtifact(tool);
      if (artifact) return `Reading ${artifact.title}`;
      const path = str(args, "path") || pTarget;
      return path ? `Reading ${fileBaseName(path)}` : t("doing.read");
    }
    case "edit": {
      const artifact = resolveToolArtifact(tool);
      if (artifact) return `Updating ${artifact.title}`;
      const path = str(args, "path") || pTarget;
      return path ? `Editing ${fileBaseName(path)}` : t("doing.edit");
    }
    case "write": {
      const artifact = resolveToolArtifact(tool);
      if (artifact) {
        return artifact.action === "update"
          ? `Updating ${artifact.title}`
          : `Creating ${artifact.title}`;
      }
      const path = str(args, "path") || pTarget;
      return path ? `Writing ${fileBaseName(path)}` : t("doing.write");
    }
    case "grep": {
      const pattern = grepTarget(args) || pTarget;
      const scope = str(args, "path");
      if (pattern && scope) return `Searching ${clip(pattern, 48)} in ${fileBaseName(scope)}`;
      if (pattern) return `Searching ${clip(pattern, 64)}`;
      if (scope) return `Searching in ${fileBaseName(scope)}`;
      return t("doing.search");
    }
    case "find": {
      const glob = strings(args, "glob").join(" ") || pTarget;
      const scope = str(args, "path");
      if (glob && scope) return `Finding ${clip(glob, 48)} in ${fileBaseName(scope)}`;
      if (glob) return `Finding ${clip(glob, 64)}`;
      if (scope) return `Finding files in ${fileBaseName(scope)}`;
      return "Finding files";
    }
    case "web_fetch": {
      const urls = strings(args, "urls");
      if (urls.length > 0) return `Fetching ${urls.map(displayUrl).join(", ")}`;
      if (pTarget) return `Fetching ${displayUrl(pTarget)}`;
      return t("doing.webFetch");
    }
    case "spawn_agent": {
      const titles = Array.isArray(args.tasks)
        ? args.tasks
            .map((item) =>
              item && typeof item === "object" ? str(item as Record<string, unknown>, "title") : "",
            )
            .filter(Boolean)
            .join(" · ")
        : str(args, "title");
      return titles ? `Running ${clip(titles, 64)}` : t("doing.subagents");
    }
    case "wait_agent": {
      const headline = toolHeadline(tool).target;
      return headline || t("doing.subagents");
    }
    case "message_agent": {
      const target = str(args, "target");
      return target ? `Messaging ${target}` : "Messaging agent";
    }
    case "stop_agent": {
      const agentId = str(args, "agent_id");
      return agentId ? `Stopping ${agentId}` : "Stopping agent";
    }
    case "sidekick":
      return t("th.working");
    case "yield":
      return "Delivering final report";
    case "skill": {
      const name = str(args, "name") || pTarget;
      return name ? `Loading skill ${name}` : "Loading skill";
    }
    case "todo":
      return "Updating tasks";
    case "plan":
    case "exit_plan":
      return t("doing.plan");
    case "ask":
      return t("doing.questions");
    case "clm_context": {
      const op = str(args, "op");
      return op ? `Updating context (${op})` : "Updating context";
    }
    default: {
      const description = str(args, "description");
      if (description) return description;
      const target = pSummary || pTarget || activitySnippet(tool, 64);
      const kind = activityKind(tool);
      const prefix =
        kind === "read" || kind === "readImage"
          ? "Reading"
          : kind === "edit"
            ? "Editing"
            : kind === "write"
              ? "Writing"
              : kind === "search" || kind === "webSearch"
                ? "Searching"
                : kind === "webFetch"
                  ? "Fetching"
                  : kind === "commands" || kind === "code"
                    ? "Running"
                    : `Calling ${toolDisplayName(tool.name, args)}`;
      if (target) {
        return prefix.startsWith("Calling ")
          ? `${prefix}: ${clip(target, 56)}`
          : `${prefix} ${clip(target, 64)}`;
      }
      return tool.name ? prefix : null;
    }
  }
}

function isActiveTool(tool: ToolBlock): boolean {
  return tool.status === "running" || tool.status === "generating" || tool.status === "queued";
}

function isActiveBash(block: Extract<Block, { kind: "bash" }>): boolean {
  return block.output === undefined && !block.job?.status?.includes("exited");
}

/** 深度优先从后往前找最内层正在运行的工具（优先真实 running / generating，跳过仅排队的计划子调用）。 */
function findActiveToolInList(tools: readonly ToolBlock[]): ToolBlock | undefined {
  for (const mode of ["live", "queued"] as const) {
    for (let index = tools.length - 1; index >= 0; index--) {
      const tool = tools[index];
      const activeChild = findActiveToolInList(tool.children);
      if (
        activeChild &&
        (mode === "live"
          ? activeChild.status === "running" || activeChild.status === "generating"
          : !activeChild.planned)
      ) {
        return activeChild;
      }
      if (mode === "live") {
        if (tool.status === "running" || tool.status === "generating") return tool;
      } else if (isActiveTool(tool) && !tool.planned) {
        return tool;
      }
    }
  }
  return undefined;
}

function findActiveWork(blocks: readonly Block[]): { id: string; text: string } | undefined {
  for (let index = blocks.length - 1; index >= 0; index--) {
    const block = blocks[index];
    if (block.kind === "tool") {
      const activeChild = findActiveToolInList(block.children);
      if (activeChild) {
        const text = formatToolFocus(activeChild);
        if (text) return { id: activeChild.id, text };
      }
      if (isActiveTool(block)) {
        const text = formatToolFocus(block);
        if (text) return { id: block.id, text };
      }
    } else if (block.kind === "bash" && isActiveBash(block)) {
      const command = firstNonEmptyLine(block.command);
      return { id: block.id, text: command ? `Running ${command}` : t("doing.commands") };
    }
  }
  return undefined;
}

/**
 * 推导当前活跃段的实时标题。
 * 优先级：自动重试 → 供应商门禁等待（冷却/探活/排队） → MCP 握手 → 正在输出正文 → 活跃工具 → 活跃思考 → 默认 `Working`。
 */
export function resolveLiveFocus(
  blocks: readonly Block[],
  options: {
    mcpConnecting?: readonly string[];
    replying?: boolean;
    retryWait?: { attempt?: number; maxAttempts?: number };
    providerWait?: LiveProviderWait;
  } = {},
): LiveFocus {
  if (options.retryWait) {
    const { attempt, maxAttempts } = options.retryWait;
    const text =
      attempt !== undefined && maxAttempts !== undefined
        ? t("th.retrying_attempt", { attempt, max: maxAttempts })
        : t("th.retrying");
    return {
      text,
      mode: "discrete",
      key: `retrying:${attempt ?? ""}:${maxAttempts ?? ""}`,
      tone: "warn",
    };
  }
  if (options.providerWait) {
    const { kind, in_flight: inFlight, limit } = options.providerWait;
    if (kind === "cooldown") {
      return {
        text: t("th.rate_limited"),
        mode: "discrete",
        key: "provider-wait:cooldown",
        tone: "warn",
      };
    }
    if (kind === "probing") {
      return {
        text: t("th.probing"),
        mode: "discrete",
        key: "provider-wait:probing",
        tone: "warn",
      };
    }
    const text =
      inFlight != null && limit != null
        ? t("th.queued_slots", { n: inFlight, limit })
        : t("th.queued");
    return {
      text,
      mode: "discrete",
      key: `provider-wait:concurrency:${inFlight ?? ""}:${limit ?? ""}`,
      tone: "warn",
    };
  }
  if (options.mcpConnecting && options.mcpConnecting.length > 0) {
    const servers = options.mcpConnecting.join(", ");
    return {
      text: t("th.mcp_connecting", { servers }),
      mode: "discrete",
      key: `mcp:${servers}`,
    };
  }
  if (options.replying) {
    return { text: t("th.replying"), mode: "discrete", key: "replying" };
  }

  const activeTool = findActiveWork(blocks);
  if (activeTool) {
    return {
      text: activeTool.text,
      mode: "discrete",
      key: `tool:${activeTool.id}:${activeTool.text}`,
    };
  }

  const last = blocks.at(-1);
  if (isStreamingReasoning(last)) {
    const { heading, pendingHeading } = extractReasoningHeading(last.text);
    if (heading) {
      return {
        text: heading,
        mode: "discrete",
        key: `heading:${last.id}:${heading}`,
      };
    }
    if (!pendingHeading) {
      const tail = extractReasoningTail(last.text);
      if (tail) {
        return {
          text: tail,
          mode: "stream",
          key: `reasoning:${last.id}`,
        };
      }
    }
  }

  return {
    text: t("th.working"),
    mode: "discrete",
    key: "working",
    fallback: true,
  };
}
