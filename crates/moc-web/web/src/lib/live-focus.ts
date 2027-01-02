// 实时工作焦点推导：把当前活跃段的思考流、压缩与全部工具调用投影为精简的单行动态标题。
// 纯函数、无 DOM 与 React 依赖；工具完成后保留精简完成态直至新思考或新工具到达，无来源时回退 `Working`。

import { resolveToolArtifact } from "@/lib/artifacts";
import { t } from "@/lib/i18n";
import { grepScope, grepTarget, parseArgs, toolDisplayName, toolHeadline } from "@/lib/tool-view";
import type { Block, ToolBlock } from "@/lib/transcript-model";
import { activityKind, isStreamingReasoning } from "@/lib/turn";
import type { LiveProviderWait } from "@/protocol/types";

export type LiveFocus = {
  /** 标题行展示的单行文案。 */
  text: string;
  /**
   * 区分"离散状态切换"与"连续自然语言思考追加"：
   * - `discrete`：工具调用 / 思考小标题 / MCP 连接 / 压缩 / Working / Replying，切换时触发切词过渡；
   * - `stream`：无小标题的连续自然语言思考，同一思考块持续追加时原地向右平滑滚动。
   */
  mode: "discrete" | "stream";
  /** 动画过渡身份键：相同 key 不触发退场/入场重播。 */
  key: string;
  /** 是否为无具体来源时的默认回退态（`Working`），供前端做防闪烁宽限。 */
  fallback?: boolean;
  /** 是否为刚完成动作的空窗驻留态（等待下一轮思考或新工具，切入新活跃动作时无需防抖）。 */
  settled?: boolean;
  /** 告警等待态（审批、自动重试、限流冷却、并发排队）：以 `text-warn` 区分于常规工作态。 */
  tone?: "warn";
};

export type ToolFocusPhase = "active" | "done";

/** 连续自然语言思考尾部采样窗口，限制每次流式增量的字符串清理为 O(1)。 */
const REASONING_TAIL_WINDOW = 320;
/** 独立标题行允许的最大字符数，避免把普通加粗长段落误判为小标题。 */
const MAX_HEADING_CHARS = 120;
/** 工具目标（文件名、搜索词、短摘要）的精简宽度上限。 */
const TARGET_MAX = 36;
/** 命令与人类描述首行的宽度上限。 */
const DESC_MAX = 48;
/** 次级目录/范围后缀的宽度上限。 */
const SCOPE_MAX = 18;

const BOLD_LINE = /^\*\*([^*\n]+?)\*\*[:：.]?$/;
const UNDERLINE_BOLD_LINE = /^__([^_\n]+?)__[:：.]?$/;
const ATX_HEADING = /^#{1,6}\s+(.+?)\s*#*$/;
const URL_RE = /^https?:\/\/\S+$/i;
const TRAILING_LINE_RANGE_RE = /:\d+(?:-\d+)?$/;
const PATH_ARG_KEYS = new Set([
  "path",
  "file_path",
  "filepath",
  "file",
  "filename",
  "target_path",
  "output_path",
  "dir",
  "directory",
  "cwd",
  "uri",
  "source",
  "dest",
  "destination",
]);
const URL_ARG_KEYS = new Set(["url", "urls", "href", "endpoint", "link"]);
const GENERIC_TEXT_KEYS = [
  "summary",
  "title",
  "query",
  "pattern",
  "command",
  "cmd",
  "name",
  "target",
  "selector",
  "topic",
  "id",
] as const;
const SKIP_FALLBACK_KEYS = new Set([
  "code",
  "content",
  "body",
  "markdown",
  "html",
  "diff",
  "patch",
  "text",
  "message",
  "report",
]);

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

function pick(phase: ToolFocusPhase, active: string, done: string): string {
  return phase === "active" ? active : done;
}

function fileBaseName(raw: string): string {
  const withoutFrag = raw.trim().split(/[?#]/, 1)[0] ?? "";
  const withoutRange = withoutFrag.replace(TRAILING_LINE_RANGE_RE, "");
  const clean = withoutRange.replace(/[\\/]+$/, "");
  return clean.split(/[\\/]/).pop() || clean;
}

function scopeBaseName(raw: string): string {
  const base = fileBaseName(raw);
  return base === "." || base === ".." ? "" : base;
}

function looksLikePath(raw: string): boolean {
  const text = raw.trim();
  if (!text || /\s/.test(text) || URL_RE.test(text)) return false;
  return (
    text.includes("/") ||
    text.includes("\\") ||
    /^(?:artifact|local|skill|history):\/\//i.test(text)
  );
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

function shortUrl(url: string, limit = TARGET_MAX): string {
  try {
    const parsed = new URL(url);
    const trimmedPath = parsed.pathname.replace(/\/+$/, "");
    if (!trimmedPath) return clip(parsed.host, limit);
    const full = `${parsed.host}${trimmedPath}`;
    if (full.length <= limit) return full;
    const segments = trimmedPath.split("/").filter(Boolean);
    if (segments.length > 1) {
      return clip(`${parsed.host}/…/${segments[segments.length - 1]}`, limit);
    }
    return clip(full, limit);
  } catch {
    return clip(url, limit);
  }
}

function formatUrlList(urls: readonly string[], limit = TARGET_MAX): string {
  if (urls.length === 0) return "";
  if (urls.length > 1) {
    const suffix = ` +${urls.length - 1}`;
    const first = shortUrl(urls[0], Math.max(12, Math.min(28, limit - suffix.length)));
    return `${first}${suffix}`;
  }
  return shortUrl(urls[0], limit);
}

function formatDescription(description: string, phase: ToolFocusPhase): string {
  const line = firstNonEmptyLine(description);
  if (phase === "active") return clip(line, DESC_MAX);
  if (/^run\s+/i.test(line)) return `Ran ${clip(line.slice(4), DESC_MAX)}`;
  return `Ran ${clip(line, DESC_MAX)}`;
}

/** 读取流式预览中的目标参数与摘要字段。 */
function previewTarget(tool: ToolBlock): string {
  return tool.preview?.target.trim() ?? "";
}

function previewSummary(tool: ToolBlock): string {
  return tool.preview?.summary.trim() ?? "";
}

function previewBodyLine(tool: ToolBlock): string {
  return firstNonEmptyLine(tool.preview?.body ?? "");
}

function splitFirstToken(raw: string): [string, string] {
  const trimmed = raw.trim();
  const space = trimmed.search(/\s/);
  if (space < 0) return [trimmed, ""];
  return [trimmed.slice(0, space), trimmed.slice(space + 1).trim()];
}

function formatCompactValue(raw: string, limit = TARGET_MAX, asPath = false): string {
  const line = firstNonEmptyLine(raw);
  if (!line) return "";
  if (URL_RE.test(line)) return shortUrl(line, limit);
  if (asPath || looksLikePath(line)) return clip(fileBaseName(line), limit);
  return clip(line, limit);
}

/** 从 MCP / 插件等通用工具参数中提取精简目标，路径一律只取文件名。 */
function extractGenericTarget(
  tool: ToolBlock,
  args: Record<string, unknown>,
  limit = TARGET_MAX,
): string {
  for (const key of PATH_ARG_KEYS) {
    const value = str(args, key);
    if (value) return clip(fileBaseName(value), limit);
  }
  for (const key of URL_ARG_KEYS) {
    const value = str(args, key);
    if (value) return shortUrl(value, limit);
    const list = strings(args, key);
    if (list.length > 0) return formatUrlList(list, limit);
  }
  for (const key of GENERIC_TEXT_KEYS) {
    const value = str(args, key);
    if (value) return formatCompactValue(value, limit);
  }

  const pTarget = previewTarget(tool);
  if (pTarget) return formatCompactValue(pTarget, limit);

  for (const [key, value] of Object.entries(args)) {
    if (SKIP_FALLBACK_KEYS.has(key) || typeof value !== "string") continue;
    const formatted = formatCompactValue(value, limit);
    if (formatted) return formatted;
  }
  return "";
}

/** 把子代理 progress 里的 `activity`（`<tool_name> <arg>`）缩为精简短语。 */
function formatSubagentActivity(raw: string): string {
  const [name, rest] = splitFirstToken(raw);
  if (!name) return "";
  switch (name) {
    case "read":
      return rest ? `Reading ${clip(fileBaseName(rest), 24)}` : "Reading files";
    case "edit":
      return rest ? `Editing ${clip(fileBaseName(rest), 24)}` : "Editing files";
    case "write":
      return rest ? `Writing ${clip(fileBaseName(rest), 24)}` : "Writing files";
    case "grep":
      return rest ? `Searching ${clip(rest, 22)}` : "Searching code";
    case "find":
      return rest ? `Finding ${clip(rest, 22)}` : "Finding files";
    case "bash":
    case "execute":
    case "browser_run":
      return rest ? `Running ${clip(rest, 24)}` : "Running command";
    case "web_fetch":
      return rest ? `Fetching ${shortUrl(rest)}` : "Fetching page";
    default: {
      const label = toolDisplayName(name);
      return rest ? `${clip(label, 16)} ${formatCompactValue(rest)}` : clip(label, 24);
    }
  }
}

function formatTodoFocus(
  args: Record<string, unknown>,
  pTarget: string,
  phase: ToolFocusPhase,
): string {
  const [previewOp, previewRest] = splitFirstToken(pTarget);
  const op = str(args, "op") || previewOp;
  const task = str(args, "task");
  const todoPhase = str(args, "phase");
  const target = task || todoPhase || (op === previewOp ? previewRest : "");

  switch (op) {
    case "init":
      return `${pick(phase, "Planning", "Planned")} tasks`;
    case "start":
      return target
        ? `${pick(phase, "Starting", "Started")} ${clip(target, TARGET_MAX)}`
        : `${pick(phase, "Starting", "Started")} task`;
    case "done":
      return target
        ? `${pick(phase, "Completing", "Completed")} ${clip(target, TARGET_MAX)}`
        : `${pick(phase, "Completing", "Completed")} task`;
    case "drop":
      return target
        ? `${pick(phase, "Dropping", "Dropped")} ${clip(target, TARGET_MAX)}`
        : `${pick(phase, "Dropping", "Dropped")} task`;
    case "block":
      return target
        ? `${pick(phase, "Blocking", "Blocked")} ${clip(target, TARGET_MAX)}`
        : `${pick(phase, "Blocking", "Blocked")} task`;
    case "unblock":
      return target
        ? `${pick(phase, "Unblocking", "Unblocked")} ${clip(target, TARGET_MAX)}`
        : `${pick(phase, "Unblocking", "Unblocked")} task`;
    case "append":
      return todoPhase
        ? `${pick(phase, "Adding to", "Added to")} ${clip(todoPhase, TARGET_MAX)}`
        : `${pick(phase, "Adding", "Added")} tasks`;
    case "view":
      return `${pick(phase, "Viewing", "Viewed")} tasks`;
    case "rm":
      return target
        ? `${pick(phase, "Removing", "Removed")} ${clip(target, TARGET_MAX)}`
        : `${pick(phase, "Removing", "Removed")} task`;
    default:
      return `${pick(phase, "Updating", "Updated")} tasks`;
  }
}

function formatJobFocus(
  args: Record<string, unknown>,
  pTarget: string,
  phase: ToolFocusPhase,
): string {
  let op = str(args, "op");
  let jobId = str(args, "job_id");
  if (!op && !jobId && pTarget) {
    const [first, rest] = splitFirstToken(pTarget);
    if (first === "wait" || first === "output" || first === "kill" || first === "list") {
      op = first;
      jobId = rest;
    } else {
      jobId = first;
    }
  }
  const id = jobId ? clip(jobId, 24) : "job";
  switch (op) {
    case "wait":
      return `${pick(phase, "Waiting for", "Waited for")} ${id}`;
    case "output":
      return `${pick(phase, "Checking", "Checked")} ${id}`;
    case "kill":
      return `${pick(phase, "Stopping", "Stopped")} ${id}`;
    case "list":
      return `${pick(phase, "Listing", "Listed")} jobs`;
    default:
      return jobId
        ? `${pick(phase, "Checking", "Checked")} ${id}`
        : `${pick(phase, "Managing", "Managed")} jobs`;
  }
}

function formatSwarmFocus(
  args: Record<string, unknown>,
  pTarget: string,
  phase: ToolFocusPhase,
): string {
  const [previewAction, previewRest] = splitFirstToken(pTarget);
  const action = str(args, "action") || previewAction;
  const target =
    str(args, "name") ||
    str(args, "channel") ||
    str(args, "title") ||
    (action === previewAction ? previewRest : "");

  switch (action) {
    case "add":
      return `${pick(phase, "Adding", "Added")} ${target ? clip(target, TARGET_MAX) : "worker"}`;
    case "status":
      return `${pick(phase, "Checking", "Checked")} swarm`;
    case "kill":
      return `${pick(phase, "Stopping", "Stopped")} ${target ? clip(target, TARGET_MAX) : "worker"}`;
    case "resume":
      return `${pick(phase, "Resuming", "Resumed")} ${target ? clip(target, TARGET_MAX) : "worker"}`;
    case "model":
      return `${pick(phase, "Switching", "Switched")} model`;
    case "models":
      return `${pick(phase, "Listing", "Listed")} models`;
    case "channel":
      return `${pick(phase, "Updating", "Updated")} ${target ? `#${clip(target, 24)}` : "channel"}`;
    default:
      return `${pick(phase, "Updating", "Updated")} swarm`;
  }
}

function formatWaitAgentFocus(
  tool: ToolBlock,
  args: Record<string, unknown>,
  pTarget: string,
  phase: ToolFocusPhase,
): string {
  const rows = tool.progress ?? [];
  if (phase === "active" && rows.length > 0) {
    const running = rows.filter((row) => row.status === "running");
    const pool = running.length > 0 ? running : rows;
    const withActivity = pool.findLast((row) => Boolean(row.activity?.trim()));
    const chosen = withActivity ?? pool[0];
    const extra = running.length > 1 ? ` +${running.length - 1}` : "";
    if (chosen.activity?.trim()) {
      const act = formatSubagentActivity(chosen.activity);
      const lead = chosen.title ? clip(chosen.title, 18) : "Waiting";
      return `${lead} · ${act}${extra}`;
    }
    if (chosen.title) {
      return `Waiting for ${clip(chosen.title, 28)}${extra}`;
    }
  }

  const ids = strings(args, "agent_ids");
  const count =
    ids.length > 0 ? ids.length : pTarget ? pTarget.split(/\s+/).filter(Boolean).length : 0;
  if (phase === "done") {
    if (rows.length === 1 && rows[0].title) {
      return `Waited for ${clip(rows[0].title, TARGET_MAX)}`;
    }
    const n = count || rows.length;
    return n > 0 ? `Waited for ${n} ${n === 1 ? "agent" : "agents"}` : "Waited for agents";
  }
  if (count > 0) {
    return `Waiting for ${count} ${count === 1 ? "agent" : "agents"}`;
  }
  const headline = tool.preview ? "" : toolHeadline(tool).target;
  return headline || "Waiting for agents";
}

/** 把单个正在执行、生成参数或刚完成的工具格式化为精简工作短语。 */
export function formatToolFocus(tool: ToolBlock, phase: ToolFocusPhase = "active"): string | null {
  const args = parseArgs(tool.arguments);
  const pTarget = previewTarget(tool);
  const pSummary = previewSummary(tool);

  switch (tool.name) {
    case "bash": {
      const description = str(args, "description") || pSummary;
      if (description) return formatDescription(description, phase);
      const command = firstNonEmptyLine(str(args, "command")) || previewBodyLine(tool);
      if (command) return `${pick(phase, "Running", "Ran")} ${clip(command, DESC_MAX)}`;
      if (pTarget) {
        return `${pick(phase, "Running", "Ran")} ${clip(firstNonEmptyLine(pTarget), DESC_MAX)}`;
      }
      return t(phase === "active" ? "doing.commands" : "done.commands");
    }
    case "execute": {
      const description = str(args, "description") || pSummary;
      if (description) return formatDescription(description, phase);
      if (pTarget) {
        return `${pick(phase, "Running", "Ran")} ${clip(firstNonEmptyLine(pTarget), DESC_MAX)}`;
      }
      return t(phase === "active" ? "doing.code" : "done.code");
    }
    case "read": {
      const artifact = resolveToolArtifact(tool);
      if (artifact) {
        return `${pick(phase, "Reading", "Read")} ${clip(artifact.title, TARGET_MAX)}`;
      }
      const path = str(args, "path") || pTarget;
      return path
        ? `${pick(phase, "Reading", "Read")} ${clip(fileBaseName(path), TARGET_MAX)}`
        : t(phase === "active" ? "doing.read" : "done.read");
    }
    case "edit": {
      const artifact = resolveToolArtifact(tool);
      if (artifact) {
        return `${pick(phase, "Updating", "Updated")} ${clip(artifact.title, TARGET_MAX)}`;
      }
      const path = str(args, "path") || pTarget;
      return path
        ? `${pick(phase, "Editing", "Edited")} ${clip(fileBaseName(path), TARGET_MAX)}`
        : t(phase === "active" ? "doing.edit" : "done.edit");
    }
    case "write": {
      const artifact = resolveToolArtifact(tool);
      if (artifact) {
        const verb =
          artifact.action === "update"
            ? pick(phase, "Updating", "Updated")
            : pick(phase, "Creating", "Created");
        return `${verb} ${clip(artifact.title, TARGET_MAX)}`;
      }
      const path = str(args, "path") || pTarget;
      return path
        ? `${pick(phase, "Writing", "Wrote")} ${clip(fileBaseName(path), TARGET_MAX)}`
        : t(phase === "active" ? "doing.write" : "done.write");
    }
    case "grep": {
      let pattern = grepTarget(args);
      let scope = scopeBaseName(grepScope(args));
      if (!pattern && pTarget) {
        if (looksLikePath(pTarget) && !scope) scope = scopeBaseName(pTarget);
        else pattern = pTarget;
      }
      const verb = pick(phase, "Searching", "Searched");
      if (pattern && scope) return `${verb} ${clip(pattern, 28)} in ${clip(scope, SCOPE_MAX)}`;
      if (pattern) return `${verb} ${clip(pattern, TARGET_MAX)}`;
      if (scope) return `${verb} in ${clip(scope, TARGET_MAX)}`;
      return t(phase === "active" ? "doing.search" : "done.search");
    }
    case "find": {
      let glob = strings(args, "glob").join(" ");
      let scope = scopeBaseName(str(args, "path"));
      if (!glob && pTarget) {
        if (!pTarget.includes("*") && looksLikePath(pTarget) && !scope) {
          scope = scopeBaseName(pTarget);
        } else {
          glob = pTarget;
        }
      }
      const verb = pick(phase, "Finding", "Found");
      if (glob && scope) return `${verb} ${clip(glob, 28)} in ${clip(scope, SCOPE_MAX)}`;
      if (glob) return `${verb} ${clip(glob, TARGET_MAX)}`;
      if (scope) return `${verb} files in ${clip(scope, TARGET_MAX)}`;
      return `${verb} files`;
    }
    case "web_fetch": {
      const urls = strings(args, "urls");
      const list = urls.length > 0 ? urls : pTarget ? pTarget.split(/\s+/).filter(Boolean) : [];
      if (list.length > 0) {
        return `${pick(phase, "Fetching", "Fetched")} ${formatUrlList(list)}`;
      }
      return t(phase === "active" ? "doing.webFetch" : "done.webFetch");
    }
    case "todo":
      return formatTodoFocus(args, pTarget, phase);
    case "TodoReminder":
      return `${pick(phase, "Checking", "Checked")} tasks`;
    case "job":
      return formatJobFocus(args, pTarget, phase);
    case "spawn_agent": {
      const entryLabels =
        tool.preview?.entries?.map((entry) => entry.label?.trim() ?? "").filter(Boolean) ?? [];
      const previewTitles = pTarget
        ? pTarget
            .split(" · ")
            .map((item) => item.trim())
            .filter(Boolean)
        : [];
      const titles = Array.isArray(args.tasks)
        ? args.tasks
            .map((item) =>
              item && typeof item === "object" ? str(item as Record<string, unknown>, "title") : "",
            )
            .filter(Boolean)
        : str(args, "title")
          ? [str(args, "title")]
          : entryLabels.length > 0
            ? entryLabels
            : previewTitles;
      if (titles.length > 1) {
        return `${pick(phase, "Spawning", "Spawned")} ${clip(titles[0], 28)} +${titles.length - 1}`;
      }
      if (titles.length === 1) {
        return `${pick(phase, "Spawning", "Spawned")} ${clip(titles[0], TARGET_MAX)}`;
      }
      return t(phase === "active" ? "doing.subagents" : "done.subagents");
    }
    case "wait_agent":
      return formatWaitAgentFocus(tool, args, pTarget, phase);
    case "list_agents":
      return `${pick(phase, "Listing", "Listed")} agents`;
    case "message_agent": {
      const target = str(args, "target") || pTarget;
      return `${pick(phase, "Messaging", "Messaged")} ${target ? clip(target, TARGET_MAX) : "agent"}`;
    }
    case "stop_agent": {
      const agentId = str(args, "agent_id") || pTarget;
      return `${pick(phase, "Stopping", "Stopped")} ${agentId ? clip(agentId, TARGET_MAX) : "agent"}`;
    }
    case "retry_agent": {
      const agentId = str(args, "agent_id") || pTarget;
      return `${pick(phase, "Retrying", "Retried")} ${agentId ? clip(agentId, TARGET_MAX) : "agent"}`;
    }
    case "sidekick":
      // 融合模式内部委派由搭档转发的真实工具或思考承担焦点，不在此抢占标题。
      return null;
    case "yield":
      return `${pick(phase, "Delivering", "Delivered")} report`;
    case "skill": {
      const name = str(args, "name") || pTarget;
      return name
        ? `${pick(phase, "Loading", "Loaded")} skill ${clip(name, TARGET_MAX)}`
        : `${pick(phase, "Loading", "Loaded")} skill`;
    }
    case "plan": {
      const title = str(args, "title") || pTarget;
      return title
        ? `${pick(phase, "Drafting", "Drafted")} ${clip(title, TARGET_MAX)}`
        : t(phase === "active" ? "doing.plan" : "done.plan");
    }
    case "exit_plan":
      return `${pick(phase, "Submitting", "Submitted")} plan`;
    case "ask": {
      const questions = Array.isArray(args.questions) ? args.questions : [];
      const first =
        questions[0] && typeof questions[0] === "object"
          ? (questions[0] as Record<string, unknown>)
          : undefined;
      const topic =
        (first && (str(first, "header") || firstNonEmptyLine(str(first, "question")))) || pTarget;
      if (topic) return `${pick(phase, "Asking", "Asked")}: ${clip(topic, TARGET_MAX)}`;
      return t(phase === "active" ? "doing.questions" : "done.questions");
    }
    case "clm_context": {
      const op = str(args, "op") || pTarget;
      if (op === "read") return `${pick(phase, "Reading", "Read")} context`;
      return `${pick(phase, "Updating", "Updated")} context`;
    }
    case "report": {
      const target = str(args, "tool") || pTarget;
      return `${pick(phase, "Reporting", "Reported")} ${target ? clip(target, TARGET_MAX) : "issue"}`;
    }
    case "swarm":
      return formatSwarmFocus(args, pTarget, phase);
    case "post_message": {
      const channel = str(args, "channel") || (pTarget && !/\s/.test(pTarget) ? pTarget : "");
      return channel
        ? `${pick(phase, "Posting to", "Posted to")} #${clip(channel, 24)}`
        : `${pick(phase, "Posting", "Posted")} update`;
    }
    case "read_board": {
      const channel = str(args, "channel") || (pTarget && !/\s/.test(pTarget) ? pTarget : "");
      return channel
        ? `${pick(phase, "Reading", "Read")} #${clip(channel, 24)}`
        : `${pick(phase, "Reading", "Read")} board`;
    }
    case "swarm_wait":
      return phase === "active" ? "Waiting for swarm" : "Checked swarm";
    case "get_goal":
      return `${pick(phase, "Reading", "Read")} goal`;
    case "create_goal": {
      const objective = firstNonEmptyLine(str(args, "objective")) || pTarget;
      return objective
        ? `${pick(phase, "Creating", "Created")} goal: ${clip(objective, 28)}`
        : `${pick(phase, "Creating", "Created")} goal`;
    }
    case "update_goal": {
      const action = str(args, "action") || pTarget;
      switch (action) {
        case "complete":
          return `${pick(phase, "Completing", "Completed")} goal`;
        case "pause":
          return `${pick(phase, "Pausing", "Paused")} goal`;
        case "resume":
          return `${pick(phase, "Resuming", "Resumed")} goal`;
        case "blocked":
          return `${pick(phase, "Marking", "Marked")} goal blocked`;
        default:
          return `${pick(phase, "Updating", "Updated")} goal`;
      }
    }
    case "browser_run": {
      const description = str(args, "description") || pSummary;
      if (description) return formatDescription(description, phase);
      return `${pick(phase, "Running", "Ran")} browser`;
    }
    case "browser_snapshot": {
      const selector = str(args, "selector") || pTarget;
      return `${pick(phase, "Snapshotting", "Snapshotted")} ${selector ? clip(selector, TARGET_MAX) : "page"}`;
    }
    case "browser_screenshot": {
      const selector = str(args, "selector") || pTarget;
      return selector
        ? `${pick(phase, "Screenshotting", "Screenshotted")} ${clip(selector, TARGET_MAX)}`
        : `${pick(phase, "Capturing", "Captured")} screenshot`;
    }
    case "browser_pause_for_user": {
      if (phase === "done") return "Resumed browser";
      const reason = firstNonEmptyLine(str(args, "reason")) || pTarget;
      return reason ? `Waiting for browser: ${clip(reason, 28)}` : "Waiting for browser";
    }
    case "browser_close":
      return `${pick(phase, "Closing", "Closed")} browser`;
    case "image_gen": {
      const isEdit = Array.isArray(args.reference_images) && args.reference_images.length > 0;
      const verb = isEdit
        ? pick(phase, "Editing", "Edited")
        : pick(phase, "Generating", "Generated");
      let outPath = str(args, "output_path");
      let prompt = firstNonEmptyLine(str(args, "prompt"));
      if (!outPath && !prompt && pTarget) {
        if (looksLikePath(pTarget)) outPath = pTarget;
        else prompt = pTarget;
      }
      if (outPath) return `${verb} ${clip(fileBaseName(outPath), TARGET_MAX)}`;
      if (prompt) return `${verb} ${clip(prompt, TARGET_MAX)}`;
      return `${verb} image`;
    }
    default: {
      const description = str(args, "description") || pSummary;
      if (description) return formatDescription(description, phase);
      const kind = activityKind(tool);
      const generic =
        kind === "read"
          ? (["Reading", "Read", "doing.read", "done.read"] as const)
          : kind === "readImage"
            ? (["Reading", "Read", "doing.readImage", "done.readImage"] as const)
            : kind === "edit"
              ? (["Editing", "Edited", "doing.edit", "done.edit"] as const)
              : kind === "write"
                ? (["Writing", "Wrote", "doing.write", "done.write"] as const)
                : kind === "search"
                  ? (["Searching", "Searched", "doing.search", "done.search"] as const)
                  : kind === "webSearch"
                    ? (["Searching", "Searched", "doing.webSearch", "done.webSearch"] as const)
                    : kind === "webFetch"
                      ? (["Fetching", "Fetched", "doing.webFetch", "done.webFetch"] as const)
                      : kind === "commands"
                        ? (["Running", "Ran", "doing.commands", "done.commands"] as const)
                        : kind === "code"
                          ? (["Running", "Ran", "doing.code", "done.code"] as const)
                          : null;
      if (generic) {
        const target = extractGenericTarget(tool, args, TARGET_MAX);
        const [activeVerb, doneVerb, activeKey, doneKey] = generic;
        return target
          ? `${pick(phase, activeVerb, doneVerb)} ${target}`
          : t(phase === "active" ? activeKey : doneKey);
      }
      const target = extractGenericTarget(tool, args, 28);
      const placeholder = t("tm.tool");
      if (!tool.name || tool.name === placeholder) {
        return target ? `${pick(phase, "Calling", "Called")} ${target}` : null;
      }
      const name = clip(toolDisplayName(tool.name, args), 28);
      const callPrefix = `${pick(phase, "Calling", "Called")} ${name}`;
      return target ? `${callPrefix}: ${target}` : callPrefix;
    }
  }
}

function isActiveTool(tool: ToolBlock): boolean {
  return tool.status === "running" || tool.status === "generating" || tool.status === "queued";
}

function isActiveBash(block: Extract<Block, { kind: "bash" }>): boolean {
  return block.output === undefined && !block.job?.status?.includes("exited");
}

function findRunningCompaction(blocks: readonly Block[]): { id: string } | undefined {
  for (let index = blocks.length - 1; index >= 0; index--) {
    const block = blocks[index];
    if (block.kind === "status" && block.compaction?.phase === "running") {
      return { id: block.id };
    }
  }
  return undefined;
}

function findAwaitingPermissionInList(tools: readonly ToolBlock[]): ToolBlock | undefined {
  for (let index = tools.length - 1; index >= 0; index--) {
    const tool = tools[index];
    const nested = findAwaitingPermissionInList(tool.children);
    if (nested) return nested;
    if (isActiveTool(tool) && tool.awaitingPermission) return tool;
  }
  return undefined;
}

function findAwaitingPermission(blocks: readonly Block[]): ToolBlock | undefined {
  for (let index = blocks.length - 1; index >= 0; index--) {
    const block = blocks[index];
    if (block.kind !== "tool") continue;
    const nested = findAwaitingPermissionInList(block.children);
    if (nested) return nested;
    if (isActiveTool(block) && block.awaitingPermission) return block;
  }
  return undefined;
}

/** 深度优先从后往前找最内层正在运行的工具（优先真实 running / generating，跳过仅排队的计划子调用与无焦点工具）。 */
function findActiveToolInListByMode(
  tools: readonly ToolBlock[],
  mode: "live" | "queued",
): { id: string; text: string } | undefined {
  for (let index = tools.length - 1; index >= 0; index--) {
    const tool = tools[index];
    const activeChild = findActiveToolInListByMode(tool.children, mode);
    if (activeChild) return activeChild;
    const matches =
      mode === "live"
        ? tool.status === "running" || tool.status === "generating"
        : isActiveTool(tool) && !tool.planned;
    if (matches) {
      const text = formatToolFocus(tool, "active");
      if (text) return { id: tool.id, text };
    }
  }
  return undefined;
}

function findActiveWork(blocks: readonly Block[]): { id: string; text: string } | undefined {
  for (const mode of ["live", "queued"] as const) {
    for (let index = blocks.length - 1; index >= 0; index--) {
      const block = blocks[index];
      if (block.kind === "tool") {
        const activeChild = findActiveToolInListByMode(block.children, mode);
        if (activeChild) return activeChild;
        const matches =
          mode === "live"
            ? block.status === "running" || block.status === "generating"
            : isActiveTool(block) && !block.planned;
        if (matches) {
          const text = formatToolFocus(block, "active");
          if (text) return { id: block.id, text };
        }
      } else if (mode === "live" && block.kind === "bash" && isActiveBash(block)) {
        const command = firstNonEmptyLine(block.command);
        return {
          id: block.id,
          text: command ? `Running ${clip(command, DESC_MAX)}` : t("doing.commands"),
        };
      }
    }
  }
  return undefined;
}

function findLastCompletedChild(
  tools: readonly ToolBlock[],
): { id: string; text: string } | undefined {
  for (let index = tools.length - 1; index >= 0; index--) {
    const tool = tools[index];
    if (tool.planned || tool.status === "cancelled" || isActiveTool(tool)) continue;
    const nested = findLastCompletedChild(tool.children);
    if (nested) return nested;
    const text = formatToolFocus(tool, "done");
    if (text) return { id: tool.id, text };
  }
  return undefined;
}

/**
 * 找本段内位于最新思考之后的最后一个已完成动作（工具 / 手动 bash / 上下文压缩），
 * 用于填补快工具结束到下一轮模型响应之间的空窗期；遇思考块即止，避免时间倒流。
 */
function findLastCompletedWork(
  blocks: readonly Block[],
  end = blocks.length,
): { id: string; text: string } | undefined {
  for (let index = end - 1; index >= 0; index--) {
    const block = blocks[index];
    if (block.kind === "reasoning") break;
    if (block.kind === "tool") {
      if (block.status === "cancelled" || isActiveTool(block)) continue;
      if (block.name === "execute") {
        const args = parseArgs(block.arguments);
        const description = str(args, "description") || previewSummary(block);
        if (!description) {
          const child = findLastCompletedChild(block.children);
          if (child) return child;
        }
      }
      const text = formatToolFocus(block, "done");
      if (text) return { id: block.id, text };
    } else if (block.kind === "bash" && !isActiveBash(block)) {
      const command = firstNonEmptyLine(block.command);
      return {
        id: block.id,
        text: command ? `Ran ${clip(command, DESC_MAX)}` : t("done.commands"),
      };
    } else if (block.kind === "status" && block.compaction?.phase === "done") {
      return { id: block.id, text: "Compacted context" };
    }
  }
  return undefined;
}

/**
 * 推导当前活跃段的实时标题。
 * 优先级：自动重试 → 供应商门禁等待 → MCP 握手 → 正在输出正文 → 上下文压缩 → 等待审批 → 活跃工具 → 活跃思考 → 最近刚完成动作 → 默认 `Working`。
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

  const compacting = findRunningCompaction(blocks);
  if (compacting) {
    return {
      text: "Compacting context",
      mode: "discrete",
      key: `compacting:${compacting.id}`,
    };
  }

  const awaiting = findAwaitingPermission(blocks);
  if (awaiting) {
    const action = formatToolFocus(awaiting, "active");
    const text = action ? `${t("act.wait_auth")} · ${clip(action, 28)}` : t("act.wait_auth");
    return {
      text,
      mode: "discrete",
      key: `approval:${awaiting.id}:${action ?? ""}`,
      tone: "warn",
    };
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
    // 首行标题尚未闭合的短瞬间，暂留前序刚完成动作避免闪回 Working。
    const prior = findLastCompletedWork(blocks, blocks.length - 1);
    if (prior) {
      return {
        text: prior.text,
        mode: "discrete",
        key: `tool-done:${prior.id}:${prior.text}`,
        settled: true,
      };
    }
  } else {
    const completed = findLastCompletedWork(blocks);
    if (completed) {
      return {
        text: completed.text,
        mode: "discrete",
        key: `tool-done:${completed.id}:${completed.text}`,
        settled: true,
      };
    }
  }

  return {
    text: t("th.working"),
    mode: "discrete",
    key: "working",
    fallback: true,
  };
}
