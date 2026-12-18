// 工具块使用隐藏／简略两个全局预设，完整结果由单块点击展开；这里定义展示策略，
// 并把工具结果文本解析成可渲染的结构。规则与 TUI（crates/moc-tui/src/render/scrollback.rs）
// 同一套：read 只占一行、grep/find 只报数量、bash 给单行命令 + 末尾 4 行输出、
// edit/write 给最多 6 行 diff。全部是纯函数，组件只负责画。

import { toolArtifactUri } from "@/lib/artifacts";
import { formatBytes as byteSize } from "@/lib/format";
import { type MsgKey, t } from "@/lib/i18n";
import { jobActive, jobFailed } from "@/lib/job-view";
import type { Block, ToolBlock } from "@/lib/transcript-model";
import { activitySnippet } from "@/lib/turn";
import { formatBytes } from "@/lib/utils";
import type {
  AgentMessageReceipt,
  AgentWaitResult,
  TodoPhase,
  TodoStatus,
  ToolDiff,
  WebDetailLevel,
} from "@/protocol/types";

export type DetailLevel = WebDetailLevel;

/** 简略档 bash 输出的末尾行数。 */
export const BRIEF_OUTPUT_ROWS = 4;
/** 简略档正文（diff、问答、通用预览）的最多行数。 */
export const BRIEF_BODY_ROWS = 6;
/** 简略档思考块露出的末尾行数。 */
export const BRIEF_THINKING_ROWS = 4;

/**
 * 正文策略：固定摘要与可展开正文分开，不允许完整档绕过固定摘要。
 * - `summary`：不展示原始正文；通知常显，网页给摘要预览，媒体按需展开
 * - `agent-preview`：简略档显示任务／交付报告开头，不展开原始载荷
 * - `title`：简略档只有标题（未知工具）
 * - `command`：单行命令 + 末尾输出（bash）
 * - `script`：execute——简略档只有标题，完整档给高亮脚本 + 结果
 * - `diff`：最多 {@link BRIEF_BODY_ROWS} 行 diff（edit、write）
 * - `todo`：简略保留前三项和后两项，完整显示全部，隐藏不显示任务项
 * - `preview`：结果开头若干行（ask、子代理类）
 */
export type BodyPolicy =
  | "summary"
  | "agent-preview"
  | "title"
  | "command"
  | "script"
  | "diff"
  | "todo"
  | "preview";

const POLICY: Record<string, BodyPolicy> = {
  read: "summary",
  grep: "summary",
  find: "summary",
  skill: "summary",
  clm_context: "summary",
  stop_agent: "summary",
  bash: "command",
  execute: "script",
  edit: "diff",
  write: "diff",
  todo: "todo",
  web_fetch: "summary",
  ask: "preview",
  spawn_agent: "agent-preview",
  yield: "agent-preview",
  message_agent: "preview",
  wait_agent: "preview",
  sidekick: "preview",
  image_gen: "preview",
};

export function bodyPolicy(name: string): BodyPolicy {
  return POLICY[name] ?? "title";
}

/** 流式参数生成阶段具备可读正文（diff / 命令 / 任务 / 文本块）的内置工具；其余工具在简略档仅展示单行标题。 */
const STREAMING_PREVIEW_BODY_TOOLS = new Set([
  "bash",
  "write",
  "edit",
  "todo",
  "spawn_agent",
  "yield",
  "message_agent",
]);

/** 接收代码/脚本文本参数的工具：完整档按代码视图渲染，简略档不吐原始代码。 */
const CODE_ARG_TOOLS: Record<string, { argKey: string; language: string }> = {
  execute: { argKey: "code", language: "javascript" },
  browser_run: { argKey: "code", language: "javascript" },
};

export function hasStreamingPreviewBody(name: string): boolean {
  return STREAMING_PREVIEW_BODY_TOOLS.has(name);
}

export function codeArgToolSpec(name: string): { argKey: string; language: string } | undefined {
  return CODE_ARG_TOOLS[name];
}

/** 同批次连续同名调用可以合并成一行：只看标题的工具才合并，带正文预览的逐个展示。 */
export function groupable(name: string): boolean {
  const policy = bodyPolicy(name);
  return policy === "title" || (policy === "summary" && name !== "web_fetch");
}

/** 内置工具的展示名（与 TUI 对齐，PascalCase）；MCP 与插件工具保留原始名称。 */
const BUILTIN_TOOL_NAMES: Record<string, string> = {
  bash: "Bash",
  read: "Read",
  edit: "Edit",
  write: "Write",
  grep: "Grep",
  find: "Find",
  execute: "Execute",
  todo: "Todo",
  report: "Report",
  web_fetch: "WebFetch",
  ask: "Ask",
  skill: "Skill",
  clm_context: "ClmContext",
  job: "Job",
  plan: "Plan",
  exit_plan: "ExitPlan",
  TodoReminder: "TodoReminder",
  spawn_agent: "SpawnAgent",
  list_agents: "ListAgents",
  message_agent: "IRC",
  stop_agent: "StopAgent",
  wait_agent: "WaitAgent",
  sidekick: "Sidekick",
  yield: "Yield",
  get_goal: "GetGoal",
  create_goal: "CreateGoal",
  update_goal: "UpdateGoal",
  browser_run: "BrowserRun",
  browser_snapshot: "BrowserSnapshot",
  browser_screenshot: "BrowserScreenshot",
  browser_pause_for_user: "BrowserPause",
  browser_close: "BrowserClose",
  image_gen: "ImageGen",
};

/** 工具标题名：内置工具用 PascalCase，手动 bash 与 IRC/Sidekick 与 TUI 对齐，MCP/插件原样展示。 */
export function toolDisplayName(name: string, args?: Record<string, unknown>): string {
  if (name === "bash" && typeof args?.exclude_from_context === "boolean") {
    return args.exclude_from_context ? t("tool.bash_excluded") : "! Bash";
  }
  return BUILTIN_TOOL_NAMES[name] ?? (name || t("tm.tool"));
}

/** 「内置工具优先」写/改拦截的固定前缀（ToolOutcome 的 `[{code}] ` 格式）。 */
export const PREFER_BUILTIN_TAG = "[E_PREFER_BUILTIN]";

/** 只读透明转发执行附加在结果末尾的模型提醒行（与 core `Verdict::forwarded_notice` 对齐）。 */
const FORWARDED_NOTICE_RE =
  /^\[Forwarded to ([a-z_]+(?:, [a-z_]+)*); call (?:[a-z_]+|built-in tools) directly next time\]$/;

/** 内置工具优先策略写/改拦截：按警告而非失败样式呈现，与 TUI `prefer_builtin_redirect` 一致。 */
export function preferBuiltinRedirect(tool: ToolBlock): boolean {
  return (
    toolFailed(tool) && tool.name === "bash" && Boolean(tool.result?.startsWith(PREFER_BUILTIN_TAG))
  );
}

export type PreferBuiltinMode = "executed" | "blocked";

export type PreferBuiltinItem = {
  /** 建议使用的内置工具规范展示名（如 `"Edit"`、`"Write"`）。 */
  tool: string;
  /** 从建议参数提取的目标路径（如有）；用于展开态面向人类的摘要，不暴露原始 JSON。 */
  path?: string;
};

export type PreferBuiltinHint = {
  /** `"executed"` = 已透明转发给内置工具执行；`"blocked"` = 已拦截未执行并提示改用内置工具。 */
  mode: PreferBuiltinMode;
  /** 导流目标内置工具的规范展示名（保序去重），如 `["Read"]`、`["Read", "Grep"]`。 */
  targets: string[];
  /** 原始内置工具名（小写，保序去重），如 `["grep"]`、`["read", "grep"]`。 */
  rawTargets: string[];
  /** 工具标题行小提示的紧凑文案，如 `"Read"`、`"Read, Grep"`、`"Find, Grep +1"`。 */
  label: string;
  /** 悬停 Tooltip 的面向人类说明。 */
  tooltip: string;
  /** 仅 `mode === "executed"`：剥离末尾模型提醒行后的干净输出正文。 */
  cleanResult?: string;
  /** 仅 `mode === "blocked"`：结构化建议项（剥离模型英文提示与 raw JSON）。 */
  items?: PreferBuiltinItem[];
};

function formatForwardLabel(targets: string[]): string {
  if (targets.length === 0) return t("act.builtin");
  return targets.length <= 2
    ? targets.join(", ")
    : `${targets.slice(0, 2).join(", ")} +${targets.length - 2}`;
}

/** 解析只读透明转发结果末尾的 `[Forwarded to ...]` 行，返回工具名与剥离后的干净正文。 */
function parseForwardedResult(
  result: string,
): { rawTargets: string[]; cleanResult: string } | null {
  const trimmed = result.replace(/\n+$/, "");
  const lastNl = trimmed.lastIndexOf("\n");
  const lastLine = lastNl === -1 ? trimmed : trimmed.slice(lastNl + 1);
  const match = FORWARDED_NOTICE_RE.exec(lastLine);
  if (!match) return null;
  const rawTargets: string[] = [];
  for (const name of match[1].split(", ")) {
    if (name && !rawTargets.includes(name)) rawTargets.push(name);
  }
  if (rawTargets.length === 0) return null;
  return {
    rawTargets,
    cleanResult: lastNl === -1 ? "" : trimmed.slice(0, lastNl),
  };
}

/** 从 `[E_PREFER_BUILTIN]` 的 `- <tool> {…}` 建议行提取结构化目标，剥离面向模型的 raw JSON。 */
function parseBlockedItems(result: string): {
  rawTargets: string[];
  targets: string[];
  items: PreferBuiltinItem[];
} {
  const rawTargets: string[] = [];
  const targets: string[] = [];
  const items: PreferBuiltinItem[] = [];
  const seenItem = new Set<string>();
  for (const line of result.split("\n").slice(1)) {
    const match = /^- (\S+)(?:\s+(.*))?$/.exec(line);
    if (!match) continue;
    const rawTool = match[1];
    const display = toolDisplayName(rawTool);
    if (!rawTargets.includes(rawTool)) {
      rawTargets.push(rawTool);
      targets.push(display);
    }
    let path: string | undefined;
    const rest = match[2]?.trim();
    if (rest?.startsWith("{")) {
      const jsonText = rest.split(" (instead of ", 1)[0] ?? rest;
      try {
        const parsed: unknown = JSON.parse(jsonText);
        if (
          parsed &&
          typeof parsed === "object" &&
          typeof (parsed as { path?: unknown }).path === "string"
        ) {
          path = (parsed as { path: string }).path;
        }
      } catch {
        // 非标准或截断 JSON 时只保留工具名。
      }
    }
    const key = `${display}\0${path ?? ""}`;
    if (!seenItem.has(key)) {
      seenItem.add(key);
      items.push(path ? { tool: display, path } : { tool: display });
    }
  }
  return { rawTargets, targets, items };
}

/**
 * 识别内置工具优先策略的两种导流结果：
 * - 纯只读透明转发执行（`[Forwarded to ...]` 尾注）
 * - 写/改拦截拒绝（`[E_PREFER_BUILTIN]` 前缀）
 * 非导流调用返回 `null`。
 */
export function preferBuiltinHint(tool: ToolBlock): PreferBuiltinHint | null {
  if (tool.name !== "bash" || !tool.result) return null;
  if (preferBuiltinRedirect(tool)) {
    const { rawTargets, targets, items } = parseBlockedItems(tool.result);
    return {
      mode: "blocked",
      rawTargets,
      targets,
      items,
      label: formatForwardLabel(targets),
      tooltip:
        targets.length > 0
          ? t("act.forward_blocked", { tools: targets.join(", ") })
          : t("act.forward_blocked_builtin"),
    };
  }
  const forwarded = parseForwardedResult(tool.result);
  if (!forwarded) return null;
  const targets = forwarded.rawTargets.map((name) => toolDisplayName(name));
  return {
    mode: "executed",
    rawTargets: forwarded.rawTargets,
    targets,
    cleanResult: forwarded.cleanResult,
    label: formatForwardLabel(targets),
    tooltip:
      targets.length > 0
        ? t("act.forward_ran", { tools: targets.join(", ") })
        : t("act.forward_ran_builtin"),
  };
}

/** 面向人类的「拦截未执行」展开摘要，剥离给模型看的英文规则与 raw JSON。 */
export function formatPreferBuiltinBlockedSummary(hint: PreferBuiltinHint): string {
  const items = hint.items ?? [];
  if (items.length === 0) {
    return hint.targets.length > 0
      ? t("tv.prefer_builtin_blocked", { targets: hint.targets.join(", ") })
      : t("tv.prefer_builtin_blocked_generic");
  }
  const parts = items.map((item) => (item.path ? `${item.tool} (${item.path})` : item.tool));
  return t("tv.prefer_builtin_blocked", { targets: parts.join(", ") });
}

function isBashFailureOutcome(outcome: BashOutcome): boolean {
  return (
    outcome.kind === "timeout" || outcome.kind === "output_limit" || outcome.kind === "infra_error"
  );
}

export function toolFailed(tool: ToolBlock): boolean {
  if (tool.job) {
    if (jobFailed(tool.job)) return true;
    // 前台 bash 实时非零/无退出码结束时带有 job 快照，若结果含 [sandbox:]/[limits:]/[E_ 等基础设施失败，需与历史回放保持一致。
    if (
      !jobActive(tool.job) &&
      tool.job.origin === "foreground" &&
      tool.job.status === "exited" &&
      tool.job.exit_code !== 0 &&
      tool.name === "bash" &&
      tool.result !== undefined
    ) {
      return parseBashOutcome(tool.result)?.kind === "infra_error";
    }
    return false;
  }
  if (tool.status === "cancelled") return false;
  if (!(tool.isError || tool.status === "error")) return false;
  if (tool.name === "bash" && tool.result !== undefined) {
    const outcome = parseBashOutcome(tool.result);
    if (outcome) return isBashFailureOutcome(outcome);
  }
  return true;
}

/**
 * 失败调用的原始结果，作为行尾失败徽标浮层的原文。
 * 只读转发执行末尾的模型提醒行与完整档一并剥离；转入后台的任务结果只是启动回执（真正输出在
 * 任务日志），不算错误内容。
 */
export function toolFailureText(tool: ToolBlock): string | undefined {
  if (!tool.result || (tool.job && tool.job.origin !== "foreground")) return undefined;
  if (!toolFailed(tool)) return undefined;
  const hint = preferBuiltinHint(tool);
  return hint?.mode === "executed" ? hint.cleanResult : tool.result;
}

export function toolExpandable(tool: ToolBlock): boolean {
  // 面向用户的会话工件（widget/sketch/artifact）未失败时在活动流保持单行直达侧栏预览，不展开原始源码/diff。
  if ((tool.name === "write" || tool.name === "edit") && toolArtifactUri(tool)) {
    return !tool.preview && toolFailed(tool);
  }
  if (tool.preview) {
    const policy = bodyPolicy(tool.name);
    if (policy === "summary" || policy === "agent-preview") return false;
    if (tool.preview.diff?.files.length) return true;
    if (tool.preview.todos?.length) return true;
    if (tool.preview.entries?.length) return true;
    if (codeArgToolSpec(tool.name)) return tool.preview.body.trim().length > 0;
    if (tool.name === "bash" || tool.name === "write") return tool.preview.body.trim().length > 0;
    return parsePartialArgs(tool.preview.body).length > 0;
  }
  const policy = bodyPolicy(tool.name);
  return (
    toolFailed(tool) ||
    (policy !== "summary" && policy !== "agent-preview") ||
    tool.images.length > 0 ||
    (tool.name === "web_fetch" && tool.result !== undefined)
  );
}

export type NoticeTone = "info" | "warn";

/** 区分常规分页续读提示与真正需要留意的截断/异常警告；与 TUI `notice_tone` 一致。 */
export function noticeTone(notice: string): NoticeTone {
  const line = notice.trimStart();
  if (
    (line.startsWith("[Showing lines ") && !line.includes("byte budget truncated")) ||
    (line.startsWith("[… ") && line.includes(" more; ")) ||
    line.startsWith("[Continue with read ")
  ) {
    return "info";
  }
  return "warn";
}

/** 只识别工具生成的通知，带行号的源码与匹配结果不在这里解包。 */
export function toolNotices(result: string): string[] {
  return result.split("\n").filter((raw) => {
    const line = raw.trimStart();
    return (
      (line.startsWith("[… ") &&
        (line.includes(" bytes omitted; full output: ") || line.includes(" more; "))) ||
      /^\[(Showing lines |File exceeds |Invalid UTF-8 |limit |Scan incomplete|skipped |More matching files; continue with skip=|Match budget reached in |namespace scan stopped after |The previous file exceeded the |Output truncated; edit anchors )/.test(
        line,
      ) ||
      (line.startsWith("[Line ") && line.includes("content omitted;")) ||
      line.startsWith("Lines shown as a size notice") ||
      line.startsWith("[Long lines omitted;") ||
      line.startsWith("[Continue with read ") ||
      (line.startsWith("[") &&
        (line.includes(" matches shown; ") ||
          (line.includes(" files exceeded the ") && line.endsWith("were not searched]")) ||
          line.endsWith(" more unreadable files skipped]") ||
          line.endsWith(" more unreadable entries skipped]")))
    );
  });
}

export type ToolWarningItem = {
  /** 合并组汇总时标注来源工具的简短目标；单条工具为空。 */
  label?: string;
  /** 面向人类的简短警告摘要。 */
  summary: string;
  /** 同类原因聚合后的受影响文件/对象短名列表（去重，展示时限量折为 +N）。 */
  targets?: string[];
};

/** 路径缩为便于浮层阅读的简短文件名（保留内部 URI 末段）。 */
function shortNoticePath(raw: string): string {
  const cleaned = raw.trim().replace(/[\\/]+$/, "");
  if (!cleaned) return raw;
  const parts = cleaned.split(/[\\/]/).filter(Boolean);
  return parts.at(-1) ?? cleaned;
}

/** 将单条工具警告转成面向人类的简短摘要，剥离发给模型的 JSON / 续页参数。 */
function summarizeWarningNotice(raw: string): string {
  const line = raw.trim();
  const outputCapped = /^\[(\d+) files, (\d+) matches shown; output capped at (\d+) bytes\./.exec(
    line,
  );
  if (outputCapped) {
    return t("tw.output_capped", {
      files: outputCapped[1],
      matches: outputCapped[2],
      size: formatBytes(Number(outputCapped[3])),
    });
  }
  const resultCapped = /^\[(\d+) files, (\d+) matches shown; /.exec(line);
  if (resultCapped) {
    return t("tw.result_capped", { files: resultCapped[1], matches: resultCapped[2] });
  }
  if (line.startsWith("[More matching files;")) return t("tw.more_files");
  const limitReached = /^\[limit (\d+) reached\b/.exec(line);
  if (limitReached) return t("tw.limit_reached", { n: limitReached[1] });
  if (line.startsWith("[Scan incomplete")) return t("tw.scan_incomplete");
  const nsStopped = /^\[namespace scan stopped after (\d+) files\]$/.exec(line);
  if (nsStopped) return t("tw.namespace_stopped", { n: nsStopped[1] });
  const largeFiles = /^\[(\d+) files exceeded the (\d+)-byte limit and were not searched\]$/.exec(
    line,
  );
  if (largeFiles) {
    return t("tw.files_too_large", {
      n: largeFiles[1],
      size: formatBytes(Number(largeFiles[2])),
    });
  }
  const unreadableFiles = /^\[(\d+) more unreadable files skipped\]$/.exec(line);
  if (unreadableFiles) return t("tw.unreadable_files", { n: unreadableFiles[1] });
  const unreadableEntries = /^\[(\d+) more unreadable entries skipped\]$/.exec(line);
  if (unreadableEntries) return t("tw.unreadable_entries", { n: unreadableEntries[1] });
  const pageTruncated = /^\[Showing lines (\d+)-(\d+) of (\d+); byte budget truncated\b/.exec(line);
  if (pageTruncated) {
    return t("tw.page_truncated", {
      start: pageTruncated[1],
      end: pageTruncated[2],
      total: pageTruncated[3],
    });
  }
  if (line.startsWith("[File exceeds ")) return t("tw.file_too_large");
  if (line.startsWith("[Invalid UTF-8 ")) return t("tw.invalid_utf8");
  if (line.startsWith("[The previous file exceeded the per-file read limit")) {
    return t("tw.write_no_diff");
  }
  if (line.startsWith("[The previous file exceeded the undo byte budget")) {
    return t("tw.write_no_undo");
  }
  const bytesOmitted = /^\[… (\d+) bytes omitted; full output: /.exec(line);
  if (bytesOmitted) {
    return t("tw.output_omitted", { size: formatBytes(Number(bytesOmitted[1])) });
  }
  if (line.startsWith("[Output truncated; edit anchors for omitted or partial results")) {
    return t("tw.anchors_partial");
  }
  if (line.startsWith("[Output truncated; edit anchors ")) return t("tw.anchors_revoked");

  // 默认清洗：去掉外层括号与发给模型的续读参数后缀，避免未知通知暴露原生指令。
  return line
    .replace(/^\[/, "")
    .replace(/\]$/, "")
    .replace(/;\s*(?:continue with|use |read with|More matching files:).*$/i, "")
    .replace(/,\s*keeping the same pattern and options$/i, "")
    .trim();
}

/**
 * 提取工具结果中的 warn 级通知并转成面向人类的结构化摘要（同类按文件聚合、长行省略合并，
 * 支持与父调用通知集合去重）。info 级常规分页不进入警告列表。
 */
export function toolWarnings(tool: ToolBlock, inherited?: ReadonlySet<string>): ToolWarningItem[] {
  if (!tool.result) return [];
  const rawNotices = [...new Set(toolNotices(tool.result))].filter(
    (note) => !inherited?.has(note) && noticeTone(note) === "warn",
  );
  if (rawNotices.length === 0) return [];

  const args = parseArgs(tool.arguments);
  const matchBudgetFiles: string[] = [];
  const longLines: { line: string; size: string }[] = [];
  let hasLongLineMeta = false;
  const skippedLarge: string[] = [];
  const skippedUnreadable: string[] = [];
  const seenSummaries = new Set<string>();
  const items: ToolWarningItem[] = [];

  const pushUnique = (summary: string, targets?: string[]) => {
    if (targets?.length) {
      items.push({ summary, targets: [...new Set(targets)] });
      return;
    }
    if (seenSummaries.has(summary)) return;
    seenSummaries.add(summary);
    items.push({ summary });
  };

  for (const note of rawNotices) {
    const trimmed = note.trim();
    const matchBudget = /^\[Match budget reached in (.+?);/.exec(trimmed);
    if (matchBudget) {
      matchBudgetFiles.push(shortNoticePath(matchBudget[1]));
      continue;
    }
    const longLine = /^\[Line (\d+) is ([^;]+); content omitted;/.exec(trimmed);
    if (longLine) {
      longLines.push({ line: longLine[1], size: longLine[2].trim() });
      continue;
    }
    if (
      trimmed.startsWith("Lines shown as a size notice") ||
      trimmed.startsWith("[Long lines omitted;")
    ) {
      hasLongLineMeta = true;
      continue;
    }
    const skipMatch = /^\[skipped (.+?):\s*(.+)\]$/.exec(trimmed);
    if (skipMatch) {
      const file = shortNoticePath(skipMatch[1]);
      if (skipMatch[2].includes("exceeds the search limit")) skippedLarge.push(file);
      else skippedUnreadable.push(file);
      continue;
    }
    pushUnique(summarizeWarningNotice(trimmed));
  }

  if (matchBudgetFiles.length > 0) {
    const limit = typeof args.limit === "number" && args.limit > 0 ? args.limit : undefined;
    pushUnique(
      limit !== undefined ? t("tw.match_limit", { limit }) : t("tw.match_budget"),
      matchBudgetFiles,
    );
  }

  if (longLines.length === 1) {
    pushUnique(t("tw.long_line_one", { line: longLines[0].line, size: longLines[0].size }));
  } else if (longLines.length > 1) {
    const sample = longLines
      .slice(0, 3)
      .map((item) => item.line)
      .join(", ");
    pushUnique(
      t("tw.long_lines_many", {
        n: longLines.length,
        lines: longLines.length > 3 ? `${sample}…` : sample,
      }),
    );
  } else if (hasLongLineMeta) {
    pushUnique(t("tw.long_lines_generic"));
  }

  if (skippedLarge.length > 0) pushUnique(t("tw.skipped_large"), skippedLarge);
  if (skippedUnreadable.length > 0) pushUnique(t("tw.skipped_unreadable"), skippedUnreadable);

  return items;
}

/** 汇总合并组内全部工具的警告摘要，附带各自简短目标便于区分来源。 */
export function toolGroupWarnings(
  tools: readonly ToolBlock[],
  inherited?: ReadonlySet<string>,
): ToolWarningItem[] {
  const items: ToolWarningItem[] = [];
  for (const tool of tools) {
    const warnings = toolWarnings(tool, inherited);
    if (warnings.length === 0) continue;
    const rawTarget = toolHeadline(tool).target;
    const isFileTarget = tool.name === "read" || tool.name === "edit" || tool.name === "write";
    const base = rawTarget ? (isFileTarget ? shortNoticePath(rawTarget) : rawTarget) : undefined;
    const label = base && base.length > 32 ? `${base.slice(0, 31)}…` : base;
    for (const warning of warnings) {
      items.push(label ? { ...warning, label } : warning);
    }
  }
  return items;
}

export type FetchedPage = {
  url: string;
  title?: string;
  tokens?: number;
  truncated?: boolean;
  error?: string;
};

/** 摘要在正文前，由 core 抓取结束时生成；不从 LLM usage 增量猜测页面用量。 */
export function fetchedPages(result: string): FetchedPage[] {
  const prefix = "Web fetch summary: ";
  if (!result.startsWith(prefix)) return [];
  try {
    const pages: unknown = JSON.parse(result.split("\n", 1)[0].slice(prefix.length));
    return Array.isArray(pages)
      ? pages.filter(
          (page): page is FetchedPage =>
            page !== null && typeof page === "object" && typeof page.url === "string",
        )
      : [];
  } catch {
    return [];
  }
}

export type SpawnedAgentRef = {
  agentId: string;
  status?: string;
  role?: string;
};

/** 解析 `spawn_agent` 工具结果 JSON 中的子代理列表，供对话流直达侧面板。 */
export function parseSpawnedAgents(result?: string): SpawnedAgentRef[] {
  if (!result) return [];
  try {
    const parsed: unknown = JSON.parse(result);
    if (!parsed || typeof parsed !== "object") return [];
    const list = (parsed as { agents?: unknown }).agents;
    if (!Array.isArray(list)) return [];
    const out: SpawnedAgentRef[] = [];
    for (const item of list) {
      if (!item || typeof item !== "object") continue;
      const agentId = (item as { agent_id?: unknown }).agent_id;
      if (typeof agentId !== "string" || !agentId) continue;
      const status = (item as { status?: unknown }).status;
      const role = (item as { role?: unknown }).role;
      out.push({
        agentId,
        status: typeof status === "string" ? status : undefined,
        role: typeof role === "string" ? role : undefined,
      });
    }
    return out;
  } catch {
    return [];
  }
}

export function agentPreviews(
  tool: ToolBlock,
): { label: string; text: string; agentId?: string }[] {
  const args = parseArgs(tool.arguments);
  if (tool.name === "yield") return [{ label: t("tool.report"), text: str(args, "report") }];
  if (tool.name !== "spawn_agent") return [];
  const spawned = parseSpawnedAgents(tool.result);
  if (Array.isArray(args.tasks)) {
    // 批量 spawn 仅在全部成功时按顺序与 tasks[] 一一对应，部分失败时避免错配 id。
    const aligned = spawned.length === args.tasks.length;
    return args.tasks.map((task: Record<string, unknown>, index: number) => ({
      label: str(task, "title") || t("tool.subagent_task"),
      text: str(task, "task"),
      agentId: aligned ? spawned[index]?.agentId : undefined,
    }));
  }
  return [
    {
      label: str(args, "title") || t("tool.subagent_task"),
      text: str(args, "task"),
      agentId: spawned[0]?.agentId,
    },
  ];
}

export function parseArgs(raw: string): Record<string, unknown> {
  try {
    const value: unknown = JSON.parse(raw);
    return value && typeof value === "object" && !Array.isArray(value)
      ? (value as Record<string, unknown>)
      : {};
  } catch {
    return {};
  }
}

/**
 * 从未闭合或被历史投影截断的工具入参 JSON 中增量提取顶层键值，
 * 避免直接暴露损坏的原始 JSON 字符流。
 */
export function parsePartialArgs(raw: string, completeContainersOnly = false): [string, string][] {
  const full = parseArgs(raw);
  const fullEntries = Object.entries(full);
  if (fullEntries.length > 0) {
    return fullEntries.map(([key, value]) => [
      key,
      typeof value === "string" ? value : JSON.stringify(value, null, 2),
    ]);
  }
  const entries: [string, string][] = [];
  const trimmed = raw.trim();
  if (!trimmed.startsWith("{")) return entries;
  // 只扫顶层键值（跳过嵌套对象/数组内容，避免误把子对象键当顶层键）。
  let i = 1;
  const len = trimmed.length;
  const skipWs = () => {
    while (i < len && /\s/.test(trimmed[i])) i++;
  };
  const readString = (): string => {
    let out = "";
    i++; // skip opening "
    while (i < len) {
      const ch = trimmed[i++];
      if (ch === "\\") {
        if (i >= len) break;
        const esc = trimmed[i++];
        if (esc === "n") out += "\n";
        else if (esc === "t") out += "\t";
        else if (esc === "r") out += "\r";
        else if (esc === "u" && i + 4 <= len) {
          const code = Number.parseInt(trimmed.slice(i, i + 4), 16);
          if (!Number.isNaN(code)) out += String.fromCharCode(code);
          i += 4;
        } else out += esc;
      } else if (ch === '"') {
        break;
      } else {
        out += ch;
      }
    }
    return out;
  };
  while (i < len) {
    skipWs();
    if (i >= len || trimmed[i] === "}") break;
    if (trimmed[i] === ",") {
      i++;
      continue;
    }
    if (trimmed[i] !== '"') break;
    const key = readString();
    skipWs();
    if (i >= len || trimmed[i] !== ":") break;
    i++;
    skipWs();
    if (i >= len) break;
    if (trimmed[i] === '"') {
      entries.push([key, readString()]);
    } else if (trimmed[i] === "{" || trimmed[i] === "[") {
      const start = i;
      let depth = 0;
      let inStr = false;
      while (i < len) {
        const ch = trimmed[i++];
        if (inStr) {
          if (ch === "\\") i++;
          else if (ch === '"') inStr = false;
        } else if (ch === '"') {
          inStr = true;
        } else if (ch === "{" || ch === "[") {
          depth++;
        } else if (ch === "}" || ch === "]") {
          depth--;
          if (depth === 0) break;
        }
      }
      const slice = trimmed.slice(start, i);
      if (depth === 0) {
        try {
          entries.push([key, JSON.stringify(JSON.parse(slice), null, 2)]);
        } catch {
          entries.push([key, slice]);
        }
      } else if (!completeContainersOnly) {
        entries.push([key, slice]);
      }
    } else {
      const start = i;
      while (i < len && !/[\s,}]/.test(trimmed[i])) i++;
      entries.push([key, trimmed.slice(start, i)]);
    }
  }
  return entries;
}

export type YieldPayload = {
  report: string;
  /** 存在且通过 JSON 解析的结构化结果（`output_schema` 子代理）。 */
  result?: unknown;
  /** 历史投影截断导致 `result` 非完整 JSON 时的原始文本回退。 */
  resultRaw?: string;
};

/** 解析 `yield` 工具入参：优先完整 JSON 解析，历史预算截断时回退增量键值提取以保住正文。 */
export function parseYieldPayload(raw: string): YieldPayload {
  try {
    const value: unknown = JSON.parse(raw);
    if (value && typeof value === "object" && !Array.isArray(value)) {
      const record = value as Record<string, unknown>;
      const report = typeof record.report === "string" ? record.report : "";
      const result =
        "result" in record && record.result !== undefined && record.result !== null
          ? record.result
          : undefined;
      return result !== undefined ? { report, result } : { report };
    }
  } catch {
    // 历史回放中超长入参可能被预算截断成非法 JSON，走下方增量提取。
  }
  let report = "";
  let result: unknown;
  let resultRaw: string | undefined;
  for (const [key, val] of parsePartialArgs(raw)) {
    if (key === "report") {
      report = val;
    } else if (key === "result" && val && val !== "null") {
      try {
        result = JSON.parse(val);
      } catch {
        resultRaw = val;
      }
    }
  }
  return {
    report,
    ...(result !== undefined ? { result } : {}),
    ...(resultRaw !== undefined ? { resultRaw } : {}),
  };
}

/** 从 `write` 已完整接收的正文构建结构化插入 diff（按完整行，用于流式/执行期零闪烁衔接）。 */
export function diffFromWriteText(path: string, content: string): ToolDiff | null {
  if (!content) return null;
  const rawLines = content.replace(/\r\n/g, "\n").split("\n");
  // 末尾以换行收尾时不额外画一个空行，与真实 ToolDiff 一致。
  if (rawLines.length > 1 && rawLines[rawLines.length - 1] === "") rawLines.pop();
  if (rawLines.length === 0) return null;
  const cap = 256;
  const shown = rawLines.slice(0, cap);
  return {
    files: [
      {
        path,
        hunks: [
          {
            old_start: 0,
            new_start: 1,
            lines: shown.map((text, index) => ({
              kind: "insert" as const,
              old_no: null,
              new_no: index + 1,
              text,
            })),
          },
        ],
      },
    ],
    truncated: rawLines.length > cap,
  };
}

/** 从 `edit` 的正式参数构建结构化 diff 预览（执行期尚未拿到权威 ToolDiff 时衔接）。 */
export function diffFromEditArgs(
  args: Record<string, unknown>,
  pathFallback = "",
): ToolDiff | null {
  const edits = args.edits;
  if (!edits || typeof edits !== "object" || Array.isArray(edits)) return null;
  const hunks: ToolDiff["files"][number]["hunks"] = [];
  let remaining = 256;
  let truncated = false;
  for (const op of ["replace", "insert", "delete"] as const) {
    const bucket = (edits as Record<string, unknown>)[op];
    if (!Array.isArray(bucket)) continue;
    for (const item of bucket) {
      if (remaining <= 0) {
        truncated = true;
        break;
      }
      if (!item || typeof item !== "object" || Array.isArray(item)) continue;
      const rec = item as Record<string, unknown>;
      const from = typeof rec.from === "number" && rec.from > 0 ? Math.floor(rec.from) : undefined;
      const to = typeof rec.to === "number" && rec.to > 0 ? Math.floor(rec.to) : undefined;
      const after =
        typeof rec.after === "number" && rec.after >= 0 ? Math.floor(rec.after) : undefined;
      if (op === "delete") {
        if (from === undefined) continue;
        const end = Math.max(from, to ?? from);
        const count = end - from + 1;
        const take = Math.min(count, 16, remaining);
        if (count > take) truncated = true;
        const lines = Array.from({ length: take }, (_, idx) => ({
          kind: "delete" as const,
          old_no: from + idx,
          new_no: null,
          text: "",
        }));
        remaining -= lines.length;
        hunks.push({ old_start: from, new_start: from, lines });
      } else {
        const text = typeof rec.text === "string" ? rec.text : "";
        if (!text) continue;
        const rawLines = text.replace(/\r\n/g, "\n").split("\n");
        if (rawLines.length > 1 && rawLines[rawLines.length - 1] === "") rawLines.pop();
        if (rawLines.length === 0) continue;
        const base = op === "insert" ? (after !== undefined ? after + 1 : undefined) : from;
        const take = Math.min(rawLines.length, remaining);
        if (rawLines.length > take) truncated = true;
        const lines = rawLines.slice(0, take).map((line, idx) => ({
          kind: "insert" as const,
          old_no: null,
          new_no: base !== undefined ? base + idx : null,
          text: line,
        }));
        remaining -= lines.length;
        hunks.push({
          old_start: from ?? after ?? 0,
          new_start: base ?? 1,
          lines,
        });
      }
    }
  }
  if (hunks.length === 0) return null;
  const path = str(args, "path") || pathFallback;
  return { files: [{ path, hunks }], truncated };
}

/** 从 `todo` 入参推导任务快照，供执行期尚无 result 时保持 TodoPhases 连续不闪烁。 */
export function todoPhasesFromArgs(args: Record<string, unknown>): TodoPhase[] {
  if (Array.isArray(args.list)) {
    const phases: TodoPhase[] = [];
    for (const rawPhase of args.list) {
      if (!rawPhase || typeof rawPhase !== "object" || Array.isArray(rawPhase)) continue;
      const obj = rawPhase as Record<string, unknown>;
      const rawItems = Array.isArray(obj.items) ? obj.items : [];
      const items = rawItems
        .map((item) =>
          typeof item === "string"
            ? item.trim()
            : item &&
                typeof item === "object" &&
                typeof (item as { task?: unknown }).task === "string"
              ? (item as { task: string }).task.trim()
              : "",
        )
        .filter(Boolean)
        .map((task) => ({ task, status: "pending" as TodoStatus }));
      if (items.length > 0) {
        phases.push({ phase: str(obj, "phase"), items });
      }
    }
    return phases;
  }
  if (Array.isArray(args.items)) {
    const items = args.items
      .filter((item): item is string => typeof item === "string" && item.trim().length > 0)
      .map((task) => ({ task: task.trim(), status: "pending" as TodoStatus }));
    if (items.length > 0) return [{ phase: str(args, "phase"), items }];
  }
  return [];
}

function str(args: Record<string, unknown>, key: string): string {
  const value = args[key];
  return typeof value === "string" ? value : "";
}

function strings(args: Record<string, unknown>, key: string): string[] {
  const value = args[key];
  return Array.isArray(value)
    ? value.filter((item): item is string => typeof item === "string")
    : [];
}

export function grepTarget(args: Record<string, unknown>): string {
  return str(args, "pattern") || strings(args, "literals").join(" ");
}

function count(n: number, singular: string, plural: string): string {
  return `${n} ${n === 1 ? singular : plural}`;
}

// ---------- 标题行 ----------

export type Headline = {
  /** 动作之后的主体：路径、命令描述、查询词。 */
  target: string;
  /** 主体之后的次级范围（grep/find 搜索根、read 目录 glob、skill 描述、sidekick 标记）。 */
  scope?: string;
  /** 右侧尾注：数量、退出码、投递结果。 */
  stat?: string;
  /** 尾注是失败信息。 */
  statError?: boolean;
  /** 尾注是警告信息（如 wait_agent 超时）。 */
  statWarn?: boolean;
  /** 覆盖默认动作名。 */
  verb?: string;
};

/** todo 摘要：与 TUI `todo_summary_spans` 同规则。 */
function todoSummary(args: Record<string, unknown>): string {
  const op =
    str(args, "op") ||
    (Array.isArray(args.list) && args.list.length > 0
      ? "init"
      : Array.isArray(args.items) && args.items.length > 0 && str(args, "phase")
        ? "append"
        : "init");
  if (op === "init") {
    const count = Array.isArray(args.list)
      ? args.list.reduce((sum, phase) => {
          const items =
            phase && typeof phase === "object"
              ? (phase as Record<string, unknown>).items
              : undefined;
          return sum + (Array.isArray(items) ? items.length : 0);
        }, 0)
      : Array.isArray(args.items)
        ? args.items.length
        : undefined;
    return count !== undefined ? `${op} ${count} tasks` : op;
  }
  if (op === "append") {
    const phase = str(args, "phase");
    const items = Array.isArray(args.items) ? args.items : undefined;
    const parts = [phase ? `${op} ${phase}` : op];
    if (items !== undefined) parts.push(`${items.length} items`);
    return parts.join(" · ");
  }
  if (op === "rm") {
    const target = str(args, "task") || str(args, "phase");
    return target ? `${op} ${target}` : op;
  }
  return op;
}

export function toolHeadline(tool: ToolBlock): Headline {
  if (tool.preview) {
    const { target, summary, body } = tool.preview;
    const parsedArgs = tool.arguments ? parseArgs(tool.arguments) : {};
    const hasParsedArgs = Object.keys(parsedArgs).length > 0;
    if (tool.name === "bash") {
      const firstLine =
        body
          .split(/\r?\n/)
          .find((line) => line.trim())
          ?.trim() ?? "";
      return { target: summary || firstLine || target };
    }
    if (tool.name === "execute" || tool.name === "browser_run") {
      return { target: summary || target };
    }
    if (tool.name === "yield") {
      return { target: t("tool.report") };
    }
    if (tool.name === "read" && hasParsedArgs) {
      const path = str(parsedArgs, "path") || target;
      const range = readRange(parsedArgs, undefined);
      const globs = strings(parsedArgs, "glob").join(" ");
      return { target: path ? `${path}${range}` : "", scope: globs || undefined };
    }
    if (tool.name === "grep" && hasParsedArgs) {
      return {
        target: grepTarget(parsedArgs) || target,
        scope: str(parsedArgs, "path") || undefined,
      };
    }
    if (tool.name === "find" && hasParsedArgs) {
      return {
        target: strings(parsedArgs, "glob").join(" ") || target,
        scope: str(parsedArgs, "path") || undefined,
      };
    }
    if (tool.name === "web_fetch") {
      const urls = target.trim().split(/\s+/).filter(Boolean);
      return {
        target: urls.map(displayUrl).join(" ") || summary,
        stat: urls.length > 1 ? count(urls.length, "page", "pages") : undefined,
      };
    }
    if (tool.name === "message_agent") {
      return { target: target ? `▶ ${target}` : summary };
    }
    if (tool.name === "image_gen") {
      const prompt = str(parsedArgs, "prompt").replace(/\s+/g, " ").trim();
      return {
        verb: "Generating",
        target: prompt || target || summary,
        scope: str(parsedArgs, "output_path") || undefined,
      };
    }
    return { target: target || summary };
  }
  const args = parseArgs(tool.arguments);
  const result = tool.result;
  const failed = toolFailed(tool);
  switch (tool.name) {
    case "read": {
      const chunk = readChunk(tool, args);
      if (chunk) return { target: `${chunk.path}:${chunk.line}`, stat: chunkProgress(chunk) };
      const query = readQueryHeadline(args);
      if (query) {
        return {
          target: `${str(args, "path")}${query.range}`,
          scope: query.scope,
        };
      }
      const range = readRange(args, result);
      const globs = strings(args, "glob").join(" ");
      const stat = !failed ? readStat(result) : undefined;
      return {
        target: `${str(args, "path")}${range}`,
        scope: globs || undefined,
        ...(stat ? { stat } : {}),
      };
    }
    case "grep":
      return {
        target: grepTarget(args),
        scope: str(args, "path") || undefined,
        stat: result !== undefined && !failed ? grepTotalText(tool, result) : undefined,
      };
    case "find":
      return {
        target: strings(args, "glob").join(" "),
        scope: str(args, "path") || undefined,
        stat:
          result !== undefined && !failed
            ? count(findTotal(tool, result), "file", "files")
            : undefined,
      };
    case "bash": {
      const description = str(args, "description");
      const target = description || (str(args, "command").trim().split("\n", 1)[0] ?? "");
      const forwardHint = preferBuiltinHint(tool);
      if (
        forwardHint?.mode === "executed" &&
        !failed &&
        forwardHint.cleanResult !== undefined &&
        forwardHint.rawTargets.length === 1 &&
        !forwardHint.cleanResult.startsWith("==> ")
      ) {
        const clean = forwardHint.cleanResult;
        const single = forwardHint.rawTargets[0];
        let stat: string | undefined;
        if (single === "grep") {
          const parsed = parseGrep(clean);
          const { matches, files } = grepTotals(tool, clean);
          stat =
            matches === 0 && parsed.groups.length > 0
              ? count(parsed.groups.length, "file", "files")
              : `${count(matches, "match", "matches")} · ${count(files, "file", "files")}`;
        } else if (single === "find") {
          stat = count(findTotal(tool, clean), "file", "files");
        } else if (single === "read") {
          stat = readStat(clean);
        }
        return { target, ...(stat ? { stat } : {}) };
      }
      const hasNonZeroOrError = tool.job
        ? !jobActive(tool.job) &&
          (jobFailed(tool.job) || tool.job.status === "killed" || tool.job.exit_code !== 0)
        : tool.isError || tool.status === "error" || tool.status === "cancelled";
      const outcome = result === undefined || !hasNonZeroOrError ? null : parseBashOutcome(result);
      return {
        target,
        stat: outcome?.label,
        statError: outcome !== null && isBashFailureOutcome(outcome),
        statWarn: outcome !== null && (outcome.kind === "exit" || outcome.kind === "signal"),
      };
    }
    case "execute":
      return { target: str(args, "description") };
    case "edit":
    case "write":
      return { target: str(args, "path") };
    case "todo": {
      const phases = result !== undefined && !failed ? parseTodo(result) : [];
      const items = phases.flatMap((phase) => phase.items);
      const done = items.filter(
        (item) => item.status === "completed" || item.status === "abandoned",
      ).length;
      return {
        target: todoSummary(args),
        stat: items.length ? `${done}/${items.length}` : undefined,
      };
    }
    case "TodoReminder":
      return { target: t("tool.todo_reminder") };
    case "web_fetch": {
      const urls = strings(args, "urls");
      return {
        target: urls.map(displayUrl).join(" "),
        stat: urls.length > 1 ? count(urls.length, "page", "pages") : undefined,
      };
    }
    case "browser_run": {
      const pageMatch = result?.match(/\[Page\]\s+(.+?)\s+—\s+(\S+)/);
      const shots = result?.match(/artifact:\/\/browser\/shot_\S+\.png/g)?.length ?? 0;
      return {
        target: str(args, "description"),
        scope: pageMatch ? displayUrl(pageMatch[2]) : undefined,
        stat: shots > 0 ? count(shots, "screenshot", "screenshots") : undefined,
      };
    }
    case "browser_snapshot": {
      const pageMatch = result?.match(/\[Page\]\s+(.+?)\s+—\s+(\S+)/);
      return {
        target: str(args, "selector") || (pageMatch ? pageMatch[1] : ""),
        scope: pageMatch ? displayUrl(pageMatch[2]) : undefined,
      };
    }
    case "browser_screenshot": {
      const shotMatch = result?.match(/\[Screenshot\]\s+(.+?)\s+—\s+(\S+)\s+\((\d+x\d+)\)/);
      return {
        target: str(args, "selector") || (shotMatch ? shotMatch[1] : ""),
        scope: shotMatch ? displayUrl(shotMatch[2]) : undefined,
        stat: shotMatch ? shotMatch[3] : undefined,
      };
    }
    case "browser_pause_for_user":
      return { target: str(args, "reason") };
    case "browser_close":
      return { target: "" };
    case "spawn_agent":
      return {
        target: Array.isArray(args.tasks)
          ? args.tasks.map((task: Record<string, unknown>) => str(task, "title")).join(" · ")
          : str(args, "title"),
        stat: Array.isArray(args.tasks) ? t("tool.tasks_n", { n: args.tasks.length }) : undefined,
      };
    case "yield":
      return { target: t("tool.report") };
    case "skill": {
      const firstLine = result?.split("\n", 1)[0] ?? "";
      const description = firstLine.startsWith("Skill description: ")
        ? firstLine.slice("Skill description: ".length)
        : undefined;
      return { target: str(args, "name"), scope: description || undefined };
    }
    case "clm_context":
      return { target: str(args, "op") };
    case "report": {
      const target = str(args, "tool");
      const kind = str(args, "kind");
      const summary = str(args, "summary");
      return {
        target: target ? (kind ? `${target} · ${kind}` : target) : summary,
        scope: target && summary ? summary : undefined,
      };
    }
    case "image_gen": {
      const prompt = str(args, "prompt").replace(/\s+/g, " ").trim();
      const parsed = !failed ? parseImageGenResult(result) : null;
      const running =
        tool.status === "running" || tool.status === "generating" || tool.status === "queued";
      const verb = running ? "Generating" : parsed?.mode === "edit" ? "Edited" : "Generated";
      return {
        verb,
        target: prompt,
        scope: str(args, "output_path") || undefined,
        stat: parsed ? count(parsed.images.length, "image", "images") : undefined,
      };
    }
    case "stop_agent":
      return { target: str(args, "agent_id") };
    case "message_agent": {
      const rawTarget = str(args, "target");
      const receipts = parseMessageReceipts(result);
      const target = rawTarget ? `▶ ${rawTarget}` : "";
      if (!receipts) return { target };
      const failedCount = receipts.filter((receipt) => receipt.outcome === "failed").length;
      const parts: string[] = [];
      if (rawTarget === "all") parts.push(t("tool.broadcast"));
      if (receipts.length === 1) {
        parts.push(receipts[0].outcome);
      } else {
        parts.push(t("tool.delivered", { n: receipts.length - failedCount }));
      }
      if (failedCount > 0) parts.push(t("tool.failed_n", { n: failedCount }));
      return {
        target,
        stat: parts.join(" · "),
        statError: failedCount > 0,
      };
    }
    case "wait_agent": {
      const ids = strings(args, "agent_ids");
      const target = ids.length > 0 ? t("tool.wait_count", { n: ids.length }) : t("tool.wait_all");
      const parsed = parseWaitResult(result);
      if (!parsed) return { target };
      const parts: string[] = [];
      if (parsed.messages_pending) parts.push(t("tool.new_messages"));
      if (parsed.timed_out) parts.push(t("tool.timed_out"));
      return {
        target,
        stat: parts.length ? parts.join(" · ") : undefined,
        statWarn: parsed.timed_out || undefined,
      };
    }
    case "sidekick": {
      const mode = str(args, "mode") || "keep";
      const first = mode === "retry" ? "retry" : (str(args, "message").split("\n", 1)[0] ?? "");
      const flags: string[] = [];
      if (mode === "compact") flags.push(t("tool.flag_compact"));
      else if (mode === "fresh") flags.push(t("tool.flag_fresh"));
      if (args.block === false) flags.push(t("tool.flag_background"));
      return {
        target: first,
        scope: flags.length ? flags.join(" · ") : undefined,
      };
    }
    case "ask": {
      const questions = Array.isArray(args.questions) ? args.questions : [];
      const first = questions[0] as { question?: unknown } | undefined;
      return {
        target:
          typeof first?.question === "string"
            ? (first.question.trim().split("\n", 1)[0] ?? "")
            : "",
        stat: questions.length > 1 ? t("tool.questions_n", { n: questions.length }) : undefined,
      };
    }
    default:
      return { target: activitySnippet(tool, 200) };
  }
}

/** `https://host/path?q` → `host/path`。 */
function displayUrl(url: string): string {
  try {
    const parsed = new URL(url);
    const path = parsed.pathname === "/" ? "" : parsed.pathname;
    return `${parsed.host}${path}`;
  } catch {
    return url;
  }
}

type ReadChunk = { path: string; line: number; start: number; end: number; total?: number };

// 历史预览可能裁掉中间正文，进度只能取自头部和续读参数，不能用 JS 字符数推算。
function readChunk(tool: ToolBlock, args = parseArgs(tool.arguments)): ReadChunk | undefined {
  const { path, byte_offset: start } = args;
  if (typeof path !== "string" || typeof start !== "number" || args.limit !== 1) return;
  if (tool.status === "running") {
    return { path, line: Number(args.offset ?? 1), start, end: start };
  }
  if (tool.status !== "completed" || !tool.result || tool.isError) return;
  const header = /^\[.*?\]\n\[Read-only line (\d+); byte_offset=(\d+); total_bytes=(\d+)\]\n/.exec(
    tool.result,
  );
  if (!header || Number(header[2]) !== start) return;
  const line = Number(header[1]);
  const total = Number(header[3]);
  const footer = tool.result.lastIndexOf("\n[Continue with read ");
  let end = total;
  if (footer >= 0) {
    const next = parseArgs(tool.result.slice(footer + "\n[Continue with read ".length, -1));
    if (
      typeof next.byte_offset !== "number" ||
      next.byte_offset <= start ||
      next.byte_offset >= total
    )
      return;
    end = next.byte_offset;
  }
  return { path, line, start, end, total };
}

function chunkProgress({ start, end, total }: ReadChunk): string {
  if (total === undefined) return `@ ${byteSize(start)}`;
  return `${start ? `${byteSize(start)}–` : ""}${byteSize(end)} / ${byteSize(total)}`;
}

function readQueryHeadline(
  args: Record<string, unknown>,
): { range: string; scope: string } | undefined {
  const raw = args.query;
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const q = raw as Record<string, unknown>;
  let range = "";
  if (typeof q.line === "number" && q.line > 0) {
    range = `:${q.line}`;
  } else if (
    typeof q.from_line === "number" &&
    q.from_line > 0 &&
    typeof q.to_line === "number" &&
    q.to_line > 0
  ) {
    range = `:${q.from_line}-${q.to_line}`;
  } else if (typeof q.from_line === "number" && q.from_line > 0) {
    range = `:${q.from_line}-`;
  } else if (typeof q.to_line === "number" && q.to_line > 0) {
    range = `:1-${q.to_line}`;
  }
  const select = typeof q.select === "string" && q.select.trim() ? q.select.trim() : "";
  const groupBy = typeof q.group_by === "string" && q.group_by.trim() ? q.group_by.trim() : "";
  let scope = select ? select : groupBy ? `group ${groupBy}` : q.count === true ? "count" : "query";
  if (typeof q.from_line === "number" && q.from_line < 0) {
    scope = `last ${Math.abs(q.from_line)} · ${scope}`;
  }
  return { range, scope };
}

export type ChildRow =
  | ToolBlock
  | { kind: "chunks"; id: string; tools: ToolBlock[]; summary: GroupSummary }
  | { kind: "reads"; id: string; tools: ToolBlock[]; summary: GroupSummary };

function isGroupableChildRead(tool: ToolBlock, chunk: ReadChunk | undefined): boolean {
  return (
    tool.name === "read" &&
    !tool.preview &&
    chunk === undefined &&
    !toolFailed(tool) &&
    tool.status !== "cancelled" &&
    tool.status !== "denied" &&
    tool.images.length === 0 &&
    !toolArtifactUri(tool)
  );
}

function childReadGroupSummary(tools: readonly ToolBlock[]): GroupSummary {
  const pathKeys: string[] = [];
  const shortNames: string[] = [];
  let queryCount = 0;
  let totalLines = 0;
  for (const tool of tools) {
    const args = parseArgs(tool.arguments);
    const rawPath = str(args, "path").trim() || tool.preview?.target?.trim();
    pathKeys.push(rawPath || tool.id);
    if (rawPath) shortNames.push(shortNoticePath(rawPath));
    if (args.query && typeof args.query === "object" && !Array.isArray(args.query)) {
      queryCount += 1;
    } else if (tool.result !== undefined && !toolFailed(tool)) {
      totalLines += tool.resultStat
        ? (tool.resultStat.read_lines ?? 0)
        : readDeliveredLines(tool.result);
    }
  }
  const uniquePaths = uniqueNonEmpty(pathKeys);
  const uniqueShorts = uniqueNonEmpty(shortNames);
  const callsStat =
    queryCount === tools.length
      ? count(tools.length, "query", "queries")
      : totalLines > 0
        ? `${count(tools.length, "read", "reads")} · ${count(totalLines, "line", "lines")}`
        : count(tools.length, "read", "reads");
  if (uniquePaths.length === 1 && uniqueShorts.length === 1) {
    return {
      target: uniqueShorts[0],
      targetTitle: uniquePaths[0],
      stat: callsStat,
    };
  }
  return {
    target: count(uniquePaths.length || tools.length, "file", "files"),
    targetTitle: uniqueShorts.length > 0 ? uniqueShorts.join(", ") : undefined,
    stat: callsStat,
  };
}

/**
 * 聚合 Execute 内的连续 read 子调用：
 * 1. 同一行严格相接的 byte_offset 分块聚成带字节进度的 `chunks` 行；
 * 2. 其余连续、未失败且非工件的 read（含 JSON/JSONL query）聚成可展开的 `reads` 折叠组；
 * 失败、取消、带图或中断的调用保持独立行。
 */
export function groupChildReads(tools: readonly ToolBlock[]): ChildRow[] {
  const rows: ChildRow[] = [];
  let previous: ReadChunk | undefined;
  let previousGroupable = false;
  for (const tool of tools) {
    const chunk = tool.name === "read" && !tool.preview ? readChunk(tool) : undefined;
    const last = rows.at(-1);
    if (
      last &&
      last.kind !== "reads" &&
      chunk &&
      previous &&
      previous.total !== undefined &&
      previous.end < previous.total &&
      previous.end === chunk.start &&
      previous.line === chunk.line &&
      previous.path === chunk.path &&
      (chunk.total === undefined || previous.total === chunk.total)
    ) {
      const group =
        last.kind === "chunks"
          ? last
          : {
              kind: "chunks" as const,
              id: last.id,
              tools: [last],
              summary: {
                target: `${shortNoticePath(chunk.path)}:${chunk.line}`,
                targetTitle: `${chunk.path}:${chunk.line}`,
                stat: "",
              },
            };
      group.tools.push(tool);
      const progress = { ...previous, end: chunk.end };
      group.summary.stat = chunkProgress(progress);
      previous = chunk.total === undefined ? undefined : progress;
      previousGroupable = false;
      rows[rows.length - 1] = group;
      continue;
    }
    const groupableRead = isGroupableChildRead(tool, chunk);
    if (groupableRead && last) {
      if (last.kind === "reads") {
        last.tools.push(tool);
        previous = undefined;
        previousGroupable = true;
        continue;
      }
      if (last.kind === "tool" && previousGroupable) {
        rows[rows.length - 1] = {
          kind: "reads",
          id: last.id,
          tools: [last, tool],
          summary: { target: "" },
        };
        previous = undefined;
        previousGroupable = true;
        continue;
      }
    }
    rows.push(tool);
    previous = chunk;
    previousGroupable = groupableRead;
  }
  for (const row of rows) {
    if (row.kind === "reads") {
      row.summary = childReadGroupSummary(row.tools);
    }
  }
  return rows;
}

/** read 标题的行号范围：结果分页 footer 优先（真实交付的行），否则按 offset/limit。 */
function readRange(args: Record<string, unknown>, result: string | undefined): string {
  const shown = result ? /\[Showing lines (\d+)-(\d+) of \d+[.;]/.exec(result) : null;
  if (shown) return `:${shown[1]}-${shown[2]}`;
  const offset = typeof args.offset === "number" ? args.offset : undefined;
  const limit = typeof args.limit === "number" ? args.limit : undefined;
  if (offset !== undefined && limit !== undefined) return `:${offset}-${offset + limit - 1}`;
  if (offset !== undefined) return `:${offset}-`;
  return "";
}

/** read 常规分页尾注：文件未读完给 `of N`，目录未列完给 `+N more`，避免下方多占一行。 */
function readStat(result: string | undefined): string | undefined {
  if (!result) return undefined;
  const shown = /\[Showing lines (\d+)-(\d+) of (\d+)[.;]/.exec(result);
  if (shown && (Number(shown[1]) > 1 || Number(shown[2]) < Number(shown[3]))) {
    return `of ${shown[3]}`;
  }
  const more = /\[… (\d+) more; /.exec(result);
  if (more) return `+${more[1]} more`;
  return undefined;
}

// ---------- grep ----------

export type GrepRow = { line: number; matched: boolean; text: string };
export type GrepGroup = { path: string; rows: GrepRow[] };
export type GrepResult = { groups: GrepGroup[]; notes: string[] };

/** 带锚点的多行分组标题：`[路径#TAG]`（TAG 为固定 4 位大写十六进制）。 */
const ANCHORED_HEADER = /^\[(.+)#[0-9A-F]{4}\]$/;
/** 带锚点的单行结果：`[路径#TAG]:12:文本` 或 `[路径#TAG]-12-文本`。 */
const ANCHORED_INLINE_ROW = /^\[(.+?)#[0-9A-F]{4}\]([:-])(\d+)\2(.*)$/;
/** 分组结果行：`  12: 文本` 或 `  12- 文本`（行首两个空格）。 */
const GROUPED_ROW = /^ {2}(\d+)([:-])(.*)$/;
/** 单行结果：`路径:12:文本` 或 `路径-12-文本`，分隔符前后一致。 */
const INLINE_ROW = /^(.+?)([:-])(\d+)\2(.*)$/;

/**
 * grep 结果的分组。格式由 core 固定（crates/moc-core/src/tools/grep.rs）：
 * 单行文件写成 `路径:行号:正文` / `[路径#TAG]:行号:正文`（匹配）或 `-` 分隔的上下文；
 * 多行文件写成路径（或 `[路径#TAG]`）标题行加若干缩进行；其余 `[` 开头的是提示行。
 * 与 TUI 的 `grep_counts` 同一套判定。
 */
export function parseGrep(result: string): GrepResult {
  const groups: GrepGroup[] = [];
  const notes: string[] = [];
  // 当前分组就是最后一组：分组行只续接它。
  for (const line of result.split("\n")) {
    if (!line) continue;
    const anchoredHeader = ANCHORED_HEADER.exec(line);
    if (anchoredHeader) {
      groups.push({ path: anchoredHeader[1], rows: [] });
      continue;
    }
    const current = groups.at(-1);
    const anchoredInline = ANCHORED_INLINE_ROW.exec(line);
    if (anchoredInline) {
      const row = {
        line: Number(anchoredInline[3]),
        matched: anchoredInline[2] === ":",
        text: anchoredInline[4],
      };
      if (current?.path === anchoredInline[1]) current.rows.push(row);
      else groups.push({ path: anchoredInline[1], rows: [row] });
      continue;
    }
    const grouped = GROUPED_ROW.exec(line);
    if (grouped && current) {
      current.rows.push({
        line: Number(grouped[1]),
        matched: grouped[2] === ":",
        text: grouped[3],
      });
      continue;
    }
    if (line.startsWith("[") || line === "No matches found" || line === "No more matching files") {
      notes.push(line);
      continue;
    }
    const inline = INLINE_ROW.exec(line);
    if (inline) {
      const row = { line: Number(inline[3]), matched: inline[2] === ":", text: inline[4] };
      if (current?.path === inline[1]) current.rows.push(row);
      else groups.push({ path: inline[1], rows: [row] });
      continue;
    }
    groups.push({ path: line, rows: [] });
  }
  return { groups, notes };
}

export function grepCounts(result: string): { matches: number; files: number } {
  let matches = 0;
  let files = 0;
  for (const group of parseGrep(result).groups) {
    const hits = group.rows.filter((row) => row.matched).length;
    matches += hits;
    if (hits > 0) files++;
  }
  return { matches, files };
}

/** `12 matches · 3 files`；与 TUI 的计数行一致。 */
export function grepCountText(result: string): string {
  const { matches, files } = grepCounts(result);
  return `${count(matches, "match", "matches")} · ${count(files, "file", "files")}`;
}

// 轻量历史只保留结果开头与末尾提示，计数改用 core 按完整结果算出的统计。
function grepTotals(tool: ToolBlock, result: string): { matches: number; files: number } {
  const stat = tool.resultStat;
  return stat
    ? { matches: stat.grep_matches ?? 0, files: stat.grep_files ?? 0 }
    : grepCounts(result);
}

function grepTotalText(tool: ToolBlock, result: string): string {
  const { matches, files } = grepTotals(tool, result);
  return `${count(matches, "match", "matches")} · ${count(files, "file", "files")}`;
}

function findTotal(tool: ToolBlock, result: string): number {
  return tool.resultStat ? (tool.resultStat.find_paths ?? 0) : findFiles(result).paths.length;
}

// ---------- find ----------

/** find 结果：路径列表 + core 追加的提示行（与 TUI 的 `find_file_count` 同一套跳过规则）。 */
export function findFiles(result: string): { paths: string[]; notes: string[] } {
  const paths: string[] = [];
  const notes: string[] = [];
  for (const raw of result.split("\n")) {
    const line = raw.trim();
    if (!line) continue;
    if (line === "No files found matching pattern" || line.startsWith("[")) {
      notes.push(line);
    } else {
      paths.push(line);
    }
  }
  return { paths, notes };
}

const EXT_LANG: Record<string, string> = {
  rs: "rust",
  ts: "typescript",
  mts: "typescript",
  cts: "typescript",
  tsx: "tsx",
  js: "javascript",
  mjs: "javascript",
  cjs: "javascript",
  jsx: "jsx",
  py: "python",
  go: "go",
  java: "java",
  c: "c",
  h: "c",
  cc: "cpp",
  cpp: "cpp",
  hpp: "cpp",
  css: "css",
  html: "html",
  json: "json",
  jsonc: "json",
  md: "markdown",
  toml: "toml",
  yaml: "yaml",
  yml: "yaml",
  sql: "sql",
  sh: "bash",
  bash: "bash",
  zsh: "bash",
  diff: "diff",
};

/** 按扩展名猜高亮语言；猜不到返回 undefined（按纯文本显示）。 */
export function languageOf(path: string): string | undefined {
  const name = path.split(/[\\/]/).pop() ?? "";
  const dot = name.lastIndexOf(".");
  return dot > 0 ? EXT_LANG[name.slice(dot + 1).toLowerCase()] : undefined;
}

// ---------- bash ----------

export type BashOutcome =
  | { kind: "timeout"; label: string }
  | { kind: "output_limit"; label: string }
  | { kind: "infra_error"; label?: string }
  | { kind: "killed"; label: string }
  | { kind: "signal"; signal: string; label: string }
  | { kind: "exit"; code: number; label: string };

/** 跨平台通用的 POSIX 信号号映射（兼容旧历史记录中的纯数字信号）。 */
const POSIX_SIGNAL_NUM: Record<string, string> = {
  "1": "SIGHUP",
  "2": "SIGINT",
  "3": "SIGQUIT",
  "4": "SIGILL",
  "5": "SIGTRAP",
  "6": "SIGABRT",
  "8": "SIGFPE",
  "9": "SIGKILL",
  "11": "SIGSEGV",
  "13": "SIGPIPE",
  "14": "SIGALRM",
  "15": "SIGTERM",
};

/** 常见系统信号描述到规范名的映射（兼容旧 PTY 记录中的 strsignal 描述）。 */
const SIGNAL_DESC_NAME: Record<string, string> = {
  hangup: "SIGHUP",
  interrupt: "SIGINT",
  quit: "SIGQUIT",
  "illegal instruction": "SIGILL",
  "trace/breakpoint trap": "SIGTRAP",
  aborted: "SIGABRT",
  "abort trap": "SIGABRT",
  "floating point exception": "SIGFPE",
  killed: "SIGKILL",
  "bus error": "SIGBUS",
  "segmentation fault": "SIGSEGV",
  "broken pipe": "SIGPIPE",
  "alarm clock": "SIGALRM",
  terminated: "SIGTERM",
  "user defined signal 1": "SIGUSR1",
  "user defined signal 2": "SIGUSR2",
};

function normalizeSignalName(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  if (/^SIG[A-Z0-9]+$/i.test(trimmed)) return trimmed.toUpperCase();
  if (/^\d+$/.test(trimmed)) return POSIX_SIGNAL_NUM[trimmed] ?? `SIG${trimmed}`;
  const base = trimmed
    .replace(/:\s*\d+$/, "")
    .trim()
    .toLowerCase();
  return SIGNAL_DESC_NAME[base] ?? trimmed;
}

/** core 在前台命令未能转后台时追加在最末尾的槽满提示。 */
const BASH_JOBS_SLOTS_TAIL = /\n\n\[jobs: still running after [^\n]+\]\s*$/;
/** core 在末尾追加的 `[limits: ...]` 资源限制诊断。 */
const BASH_LIMITS_TAIL = /(?:^|\n+)\[limits:[^\n]*\s*$/;
/** core 在末尾追加的信号终止诊断（兼容新版规范名与旧版纯数字/系统描述）。 */
const BASH_SIGNAL_TAIL = /(?:^|\n)\(terminated by signal:?\s+([^\n)]+)\)\s*$/;
/** core 在末尾追加的 `[sandbox: ...]` 沙盒拒绝诊断（可能跨多行）。 */
const BASH_SANDBOX_TAIL = /(?:^|\n+)\[sandbox:[^\n]*(?:\n\[sandbox:[^\n]*)*\s*$/;
/** 开头的基础设施/策略错误前缀（`[E_...]`、`[sandbox:`、`[limits:`）。 */
const BASH_INFRA_PREFIX = /^\s*\[(?:E_|sandbox:|limits:)/;
/** core 在命令输出末尾追加的终态（crates/moc-core/src/tools/bash.rs）。 */
const BASH_EXIT_TAIL =
  /(?:^|\n)\((exit -?\d+|killed after \d+s timeout|killed after output limit|killed)\)\s*$/;

/**
 * 解析 bash 结果的终态分类，保持前台实时与历史回放和后台任务同一展示语义：
 * - 普通非零退出（`exit N`）与信号终止仅作温和警示，不视为工具失败；
 * - 纯粹 `(killed)` 视作已停止；
 * - 超时、输出超限与 `[sandbox:` / `[limits:` / `[E_` 基础设施或策略错误视为明确失败。
 */
export function parseBashOutcome(result: string): BashOutcome | null {
  let body = result.replace(BASH_JOBS_SLOTS_TAIL, "");
  let hasInfraError = BASH_INFRA_PREFIX.test(body);

  if (BASH_LIMITS_TAIL.test(body)) {
    hasInfraError = true;
    body = body.replace(BASH_LIMITS_TAIL, "");
  }

  let signal: string | null = null;
  const signalMatch = BASH_SIGNAL_TAIL.exec(body);
  if (signalMatch) {
    const normalized = normalizeSignalName(signalMatch[1]);
    if (normalized) signal = normalized;
    body = body.slice(0, signalMatch.index);
  }

  if (BASH_SANDBOX_TAIL.test(body)) {
    hasInfraError = true;
    body = body.replace(BASH_SANDBOX_TAIL, "");
  }

  const exitMatch = BASH_EXIT_TAIL.exec(body);
  if (exitMatch) {
    const text = exitMatch[1];
    if (text.startsWith("killed after ") && text.includes("timeout")) {
      return { kind: "timeout", label: "timeout" };
    }
    if (text === "killed after output limit") {
      return { kind: "output_limit", label: "killed" };
    }
    if (text === "killed") {
      return hasInfraError
        ? { kind: "infra_error", label: t("act.job_killed") }
        : { kind: "killed", label: t("act.job_killed") };
    }
    if (text.startsWith("exit ")) {
      const code = Number(text.slice(5));
      if (code === 0) return hasInfraError ? { kind: "infra_error" } : null;
      return hasInfraError
        ? { kind: "infra_error", label: text }
        : { kind: "exit", code, label: text };
    }
  }

  if (signal) {
    return hasInfraError
      ? { kind: "infra_error", label: signal }
      : { kind: "signal", signal, label: signal };
  }

  if (hasInfraError) return { kind: "infra_error" };
  return null;
}

/** 非零退出 / 信号终止 / 被杀 / 超时时的尾注文本；正常结束返回 null。 */
export function commandExit(result: string): string | null {
  return parseBashOutcome(result)?.label ?? null;
}

/** 去掉末尾空行后的最后 `rows` 行，以及被折掉的行数。 */
export function tailLines(text: string, rows: number): { lines: string[]; hidden: number } {
  const all = text.replace(/\s+$/, "").split("\n");
  if (all.length === 1 && all[0] === "") return { lines: [], hidden: 0 };
  return { lines: all.slice(-rows), hidden: Math.max(0, all.length - rows) };
}

/** 去掉开头 / 末尾空行后的前 `rows` 行，以及被折掉的行数。 */
export function headLines(text: string, rows: number): { lines: string[]; hidden: number } {
  const all = text.trim().split("\n");
  if (all.length === 1 && all[0] === "") return { lines: [], hidden: 0 };
  return { lines: all.slice(0, rows), hidden: Math.max(0, all.length - rows) };
}

// ---------- todo ----------

const TODO_MARK: Record<string, TodoStatus> = {
  "[ ]": "pending",
  "[/]": "in_progress",
  "[x]": "completed",
  "[!]": "blocked",
  "[-]": "abandoned",
};

/** todo 结果文本（crates/moc-core/src/tools/todo.rs 的 `render`）→ 阶段列表。 */
export function parseTodo(result: string): TodoPhase[] {
  const phases: TodoPhase[] = [];
  for (const line of result.split("\n")) {
    const item = /^ {2}(\[[ /x!-]\]) (.*)$/.exec(line);
    if (item) {
      const status = TODO_MARK[item[1]];
      const phase = phases.at(-1);
      if (status && phase) {
        const reason = /^(.*) \(([^()]*)\)$/.exec(item[2]);
        phase.items.push(
          reason ? { status, task: reason[1], reason: reason[2] } : { status, task: item[2] },
        );
      }
    } else if (line.trim() && line !== "No todos.") {
      phases.push({ phase: line, items: [] });
    }
  }
  return phases;
}

// ---------- diff ----------

export type DiffPreview = { diff: ToolDiff; hidden: number };

/** diff 的前 `rows` 行（跨文件、跨 hunk 计数），以及被折掉的行数。 */
export function previewDiff(diff: ToolDiff, rows: number): DiffPreview {
  let budget = rows;
  let hidden = 0;
  const files = diff.files.map((file) => ({
    ...file,
    hunks: file.hunks.flatMap((hunk) => {
      const keep = hunk.lines.slice(0, Math.max(0, budget));
      hidden += hunk.lines.length - keep.length;
      budget -= keep.length;
      return keep.length ? [{ ...hunk, lines: keep }] : [];
    }),
  }));
  return { diff: { ...diff, files: files.filter((file) => file.hunks.length > 0) }, hidden };
}

// ---------- 档位 ----------

/** 单块手动切换后的形态：完整 ↔ 当前档位的收起形态（完整档下收起为隐藏）。 */
export function toggledLevel(axis: DetailLevel, current: DetailLevel): DetailLevel {
  if (current !== "full") return "full";
  return axis === "full" ? "hidden" : axis;
}

/** 工具全局只循环隐藏／简略；完整结果由单条工具手动展开。 */
export const NEXT_LEVEL: Record<DetailLevel, DetailLevel> = {
  hidden: "brief",
  brief: "hidden",
  full: "hidden",
};

export const LEVEL_LABEL: Record<DetailLevel, MsgKey> = {
  hidden: "level.hidden",
  brief: "level.brief",
  full: "level.full",
};

// ---------- 子代理 / ask 结构化解析 ----------

/** 解析 `message_agent` 的投递回执（与 TUI `message_receipts` 同口径）。 */
export function parseMessageReceipts(result?: string): AgentMessageReceipt[] | null {
  if (!result) return null;
  try {
    const parsed: unknown = JSON.parse(result);
    if (
      !parsed ||
      typeof parsed !== "object" ||
      !Array.isArray((parsed as { receipts?: unknown }).receipts)
    ) {
      return null;
    }
    const receipts = (parsed as { receipts: unknown[] }).receipts.filter(
      (item): item is AgentMessageReceipt =>
        item !== null &&
        typeof item === "object" &&
        typeof (item as Record<string, unknown>).title === "string" &&
        typeof (item as Record<string, unknown>).outcome === "string",
    );
    return receipts;
  } catch {
    return null;
  }
}

/** 解析 `wait_agent` 的等待结果（与 TUI `wait_result` 同口径）。 */
export function parseWaitResult(result?: string): AgentWaitResult | null {
  if (!result) return null;
  try {
    const parsed: unknown = JSON.parse(result);
    if (
      !parsed ||
      typeof parsed !== "object" ||
      !Array.isArray((parsed as { agents?: unknown }).agents)
    ) {
      return null;
    }
    return parsed as AgentWaitResult;
  } catch {
    return null;
  }
}

export type SidekickStructuredResult = {
  status: string;
  changesCount: number;
  passed: number;
  failed: number;
  notRun: number;
  openIssues: string[];
};

export type SidekickParsedResult = {
  status?: string;
  delivery?: string;
  model?: string;
  note?: string;
  report?: string;
  structured?: SidekickStructuredResult;
};

/** 解析 `sidekick` 的 JSON 结果（与 TUI `sidekick_tool_rows` 同口径）。 */
export function parseSidekickResult(result?: string): SidekickParsedResult | null {
  if (!result) return null;
  try {
    const raw: unknown = JSON.parse(result);
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
    const obj = raw as Record<string, unknown>;
    if (
      !("status" in obj) &&
      !("delivery" in obj) &&
      !("report" in obj) &&
      !("note" in obj) &&
      !("result" in obj)
    ) {
      return null;
    }
    let structured: SidekickStructuredResult | undefined;
    if (obj.result && typeof obj.result === "object" && !Array.isArray(obj.result)) {
      const res = obj.result as Record<string, unknown>;
      const verification = Array.isArray(res.verification) ? res.verification : [];
      const countOutcome = (outcome: string) =>
        verification.filter(
          (item) =>
            item !== null &&
            typeof item === "object" &&
            (item as Record<string, unknown>).outcome === outcome,
        ).length;
      structured = {
        status: typeof res.status === "string" ? res.status : "",
        changesCount: Array.isArray(res.changes) ? res.changes.length : 0,
        passed: countOutcome("passed"),
        failed: countOutcome("failed"),
        notRun: countOutcome("not_run"),
        openIssues: Array.isArray(res.open_issues)
          ? res.open_issues.filter((item): item is string => typeof item === "string")
          : [],
      };
    }
    return {
      status: typeof obj.status === "string" && obj.status ? obj.status : undefined,
      delivery: typeof obj.delivery === "string" && obj.delivery ? obj.delivery : undefined,
      model: typeof obj.model === "string" && obj.model ? obj.model : undefined,
      note: typeof obj.note === "string" && obj.note ? obj.note : undefined,
      report: typeof obj.report === "string" && obj.report ? obj.report : undefined,
      structured,
    };
  } catch {
    return null;
  }
}

export type AskAnswerPair = { key: string; answer: string; unanswered: boolean };

const ASK_UNANSWERED = "The user did not answer.";
const ASK_TIMEOUT = "The user did not answer within the time limit; continue without an answer.";

/** 解析 `ask` 问答对（与 TUI `ask_answer_pairs` 同规则，剥离尾部的附属上下文块并保留多行换行）。 */
export function parseAskAnswers(tool: ToolBlock): AskAnswerPair[] {
  if (!tool.result) return [];
  const attachedAt = tool.result.indexOf("\n\nAttached context:\n");
  const body = attachedAt >= 0 ? tool.result.slice(0, attachedAt) : tool.result;
  const trimmed = body.trimEnd();
  if (!trimmed) return [];
  if (trimmed === ASK_TIMEOUT) {
    return [{ key: "", answer: t("tool.ask_timeout"), unanswered: true }];
  }
  if (trimmed === ASK_UNANSWERED) {
    return [{ key: "", answer: t("tool.ask_unanswered"), unanswered: true }];
  }
  const args = parseArgs(tool.arguments);
  const questions = (Array.isArray(args.questions) ? args.questions : []).map((question) => {
    const obj =
      question && typeof question === "object" ? (question as Record<string, unknown>) : {};
    const id = typeof obj.id === "string" ? obj.id : "";
    const header = typeof obj.header === "string" ? obj.header.trim() : "";
    return { id, key: header || id };
  });
  const lines = trimmed.split("\n");
  const start = trimmed.startsWith("User answers:") ? 1 : 0;
  const pairs: { id: string; answer: string }[] = [];
  for (let index = start; index < lines.length; index++) {
    const line = lines[index];
    const matched = questions.find((q) => q.id && line.startsWith(`${q.id}: `));
    if (matched) {
      pairs.push({ id: matched.id, answer: line.slice(matched.id.length + 2) });
    } else if (pairs.length > 0) {
      pairs[pairs.length - 1].answer += `\n${line}`;
    } else if (questions.length === 1) {
      pairs.push({ id: questions[0].id, answer: line });
    }
  }
  return pairs.map((pair, index) => {
    const key =
      questions.find((q) => q.id === pair.id)?.key || questions[index]?.key || t("tool.ask_answer");
    const unanswered = pair.answer === ASK_UNANSWERED;
    return {
      key,
      answer: unanswered ? t("tool.ask_unanswered") : pair.answer,
      unanswered,
    };
  });
}

// ---------- 合并 ----------

export type GroupSummary = {
  /** 外层聚合后的精简目标文案（如 `2 files · 22 lines`、`3 searches`、`2 calls`）。 */
  target: string;
  /** 悬停提示里的去重子项摘要。 */
  targetTitle?: string;
  /** 右侧聚合统计尾注（如 grep 的 `6 matches · 4 files`、find 的 `8 files`）。 */
  stat?: string;
};

/** 统计单次 `read` 实际交付的正文行数；目录读取或尚未返回结果计 0。 */
function readDeliveredLines(result: string | undefined): number {
  if (!result) return 0;
  const shown = /\[Showing lines (\d+)-(\d+) of \d+[.;]/.exec(result);
  if (shown) {
    const start = Number(shown[1]);
    const end = Number(shown[2]);
    if (end >= start) return end - start + 1;
  }
  if (/^\[Read-only line \d+;/m.test(result)) return 1;
  let lines = 0;
  for (const line of result.split("\n")) {
    if (/^\d+│/.test(line) || /^\[Line \d+ is /.test(line)) lines++;
  }
  return lines;
}

function uniqueNonEmpty(items: readonly string[]): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  for (const raw of items) {
    const value = raw.trim();
    if (!value || seen.has(value)) continue;
    seen.add(value);
    out.push(value);
  }
  return out;
}

/**
 * 批量合并组的外层精简摘要：不拼接全部子工具参数，按工具类型聚合计数；
 * 同批多次读取同一文件只计为 1 个文件。
 */
export function toolGroupSummary(name: string, tools: readonly ToolBlock[]): GroupSummary {
  const done = tools.filter((tool) => tool.result !== undefined && !toolFailed(tool));
  switch (name) {
    case "read": {
      const pathKeys: string[] = [];
      const shortNames: string[] = [];
      for (const tool of tools) {
        const rawPath =
          str(parseArgs(tool.arguments), "path").trim() || tool.preview?.target?.trim();
        pathKeys.push(rawPath || tool.id);
        if (rawPath) shortNames.push(shortNoticePath(rawPath));
      }
      const uniqueFiles = uniqueNonEmpty(pathKeys);
      const uniqueShorts = uniqueNonEmpty(shortNames);
      const filePart = count(uniqueFiles.length || tools.length, "file", "files");
      const totalLines = done.reduce(
        (sum, tool) =>
          sum +
          (tool.resultStat ? (tool.resultStat.read_lines ?? 0) : readDeliveredLines(tool.result)),
        0,
      );
      return {
        target: totalLines > 0 ? `${filePart} · ${count(totalLines, "line", "lines")}` : filePart,
        targetTitle: uniqueShorts.length > 0 ? uniqueShorts.join(", ") : undefined,
      };
    }
    case "grep": {
      const patterns = uniqueNonEmpty(
        tools.map(
          (tool) => grepTarget(parseArgs(tool.arguments)).trim() || toolHeadline(tool).target,
        ),
      );
      let stat: string | undefined;
      if (done.length > 0) {
        const total = done.reduce(
          (sum, tool) => {
            const counts = grepTotals(tool, tool.result as string);
            return { matches: sum.matches + counts.matches, files: sum.files + counts.files };
          },
          { matches: 0, files: 0 },
        );
        stat = `${count(total.matches, "match", "matches")} · ${count(total.files, "file", "files")}`;
      }
      return {
        target: count(tools.length, "search", "searches"),
        targetTitle: patterns.length > 0 ? patterns.join(", ") : undefined,
        ...(stat ? { stat } : {}),
      };
    }
    case "find": {
      const globs = uniqueNonEmpty(
        tools.map(
          (tool) =>
            strings(parseArgs(tool.arguments), "glob").join(" ") || toolHeadline(tool).target,
        ),
      );
      let stat: string | undefined;
      if (done.length > 0) {
        const files = done.reduce((sum, tool) => sum + findTotal(tool, tool.result as string), 0);
        stat = count(files, "file", "files");
      }
      return {
        target: count(tools.length, "search", "searches"),
        targetTitle: globs.length > 0 ? globs.join(", ") : undefined,
        ...(stat ? { stat } : {}),
      };
    }
    case "skill": {
      const names = uniqueNonEmpty(
        tools.map(
          (tool) => str(parseArgs(tool.arguments), "name").trim() || toolHeadline(tool).target,
        ),
      );
      return {
        target: count(names.length || tools.length, "skill", "skills"),
        targetTitle: names.length > 0 ? names.join(", ") : undefined,
      };
    }
    case "clm_context": {
      const ops = uniqueNonEmpty(
        tools.map(
          (tool) => str(parseArgs(tool.arguments), "op").trim() || toolHeadline(tool).target,
        ),
      );
      return {
        target: count(tools.length, "call", "calls"),
        targetTitle: ops.length > 0 ? ops.join(", ") : undefined,
      };
    }
    case "stop_agent": {
      const agents = uniqueNonEmpty(
        tools.map(
          (tool) => str(parseArgs(tool.arguments), "agent_id").trim() || toolHeadline(tool).target,
        ),
      );
      return {
        target: count(agents.length || tools.length, "agent", "agents"),
        targetTitle: agents.length > 0 ? agents.join(", ") : undefined,
      };
    }
    default: {
      const titles = uniqueNonEmpty(tools.map((tool) => toolHeadline(tool).target));
      return {
        target: count(tools.length, "call", "calls"),
        targetTitle: titles.length > 0 ? titles.join(", ") : undefined,
      };
    }
  }
}
export type ImageGenParsedItem = {
  target: string;
  dimensions?: string;
  mimeType?: string;
  size?: string;
  revisedPrompt?: string;
};

export type ImageGenParsedResult = {
  model: string;
  mode: "generate" | "edit";
  images: ImageGenParsedItem[];
};

const IMAGE_GEN_HEADER_RE = /^Generated \d+ images? \((.+), (generate|edit)\):$/;
const IMAGE_GEN_ITEM_RE = /^- (\S+) \(([^)]+)\)$/;

/** 解析内置 `image_gen` 工具的文本结果，提取模型、模式、每张图的目标路径/URI、尺寸与修订提示词。 */
export function parseImageGenResult(result?: string): ImageGenParsedResult | null {
  if (!result) return null;
  const lines = result.split(/\r?\n/);
  const header = IMAGE_GEN_HEADER_RE.exec(lines[0]?.trim() ?? "");
  if (!header) return null;
  const model = header[1];
  const mode = header[2] as "generate" | "edit";
  const images: ImageGenParsedItem[] = [];
  for (let i = 1; i < lines.length; i++) {
    const raw = lines[i];
    const itemMatch = IMAGE_GEN_ITEM_RE.exec(raw);
    if (itemMatch) {
      const target = itemMatch[1];
      const parts = itemMatch[2].split(",").map((p) => p.trim());
      let dimensions: string | undefined;
      let mimeType: string | undefined;
      let size: string | undefined;
      if (parts.length >= 3 && /^\d+x\d+$/i.test(parts[0])) {
        dimensions = parts[0].replace(/x/i, "×");
        mimeType = parts[1];
        size = parts[2];
      } else if (parts.length >= 2) {
        mimeType = parts[0];
        size = parts[1];
      }
      images.push({ target, dimensions, mimeType, size });
      continue;
    }
    const trimmed = raw.trim();
    if (trimmed.startsWith("revised_prompt: ") && images.length > 0) {
      const last = images[images.length - 1];
      last.revisedPrompt = trimmed.slice("revised_prompt: ".length).trim();
    }
  }
  return images.length > 0 ? { model, mode, images } : null;
}

export type ActivityItem =
  | { kind: "block"; block: Block }
  | { kind: "group"; id: string; name: string; tools: ToolBlock[] };

/** 同一模型响应（batchId 相同）里连续的同名、可合并工具收成一组；单个调用保持原样。 */
export function groupActivity(blocks: Block[]): ActivityItem[] {
  const items: ActivityItem[] = [];
  for (const block of blocks) {
    const last = items.at(-1);
    const previous =
      last?.kind === "group" ? last.tools.at(-1) : last?.block.kind === "tool" ? last.block : null;
    const unnamedPreview = Boolean(
      block.kind === "tool" && block.preview && (!block.name || block.name === t("tm.tool")),
    );
    if (
      block.kind === "tool" &&
      !unnamedPreview &&
      previous &&
      block.batchId !== undefined &&
      previous.batchId === block.batchId &&
      previous.name === block.name &&
      groupable(block.name) &&
      !toolFailed(previous) &&
      !toolFailed(block) &&
      previous.images.length === 0 &&
      block.images.length === 0
    ) {
      if (last?.kind === "group") last.tools.push(block);
      else
        items[items.length - 1] = {
          kind: "group",
          id: previous.id,
          name: block.name,
          tools: [previous, block],
        };
      continue;
    }
    items.push({ kind: "block", block });
  }
  return items;
}
