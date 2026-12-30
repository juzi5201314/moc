// 斜杠命令结构化参数引擎：分组排序、状态前提与冲突门控、动态候选供给、二级菜单条目构建、
// 阶段二参数解析与统一命令调用解析器（菜单、胶囊、提交共用同一套事实来源）。

import { type MsgKey, t } from "@/lib/i18n";
import type { SlashCommand } from "@/lib/slash";
import type {
  CommandParamKind,
  CommandParamMeta,
  GrillIntensity,
  McpServerInfo,
  McpServerPhase,
  SessionAutonomy,
  SessionConflictTag,
  SessionPermission,
  SessionRequirementTag,
} from "@/protocol/types";

/** flag 关闭的命令（`features` 未加载时视为开启）。 */
export function isCommandFlagDisabled(
  command: SlashCommand,
  features?: Record<string, boolean>,
): boolean {
  return command.flag !== undefined && features?.[command.flag] === false;
}

/** 光标处的斜杠命令触发窗口：支持行首（含已有尾随正文）以及正文中间/末尾按空白切分后就地输入 `/xxx`。 */
export type SlashTrigger = {
  /** 待替换或剥离的原始片段起始下标（`/` 所在位置）。 */
  start: number;
  /** 待替换的结束下标（等于当前光标位置）。 */
  end: number;
  /** 去掉前导 `/` 后的查询串（仅含 `[\w-]*`）。 */
  query: string;
  /** 是否位于整条草稿开头（仅前导水平空白）；false 表示位于正文中间或末尾，确认后需提升到草稿开头。 */
  atStart: boolean;
  /** 除去本次触发片段后，输入框是否仍包含其他正文内容。 */
  hasBody: boolean;
  /** 触发片段所在位置之前是否紧邻换行（用于剥离中间片段时保留换行结构）。 */
  precededByNewline: boolean;
};

const SLASH_QUERY_CHAR_RE = /^\/([\p{L}\p{N}_-]*)$/u;
const SLASH_TRIGGER_RE = /(?:^|([ \t\r\n]))(\/([\p{L}\p{N}_-]*))$/u;
const ALNUM_CHAR_RE = /[\p{L}\p{N}]/u;

/** 文本匹配结果：包含排序层级（越小越优）与目标码点下标（用于高亮）。 */
export type TextMatch = {
  /** 0 精确、1 前缀、2 词边界连续子串、3 普通连续子串、4 词边界锚定子序列。 */
  tier: number;
  /** 同层级次级排位（越小越优；tier 0/1 恒为 0 以保留原顺序）。 */
  secondary: number;
  /** 命中字符在目标文本中的码点下标（升序，与 `Array.from(text)` 一一对应）。 */
  indices: number[];
};

function lowerCodePoints(text: string): string[] {
  return Array.from(text, (ch) => ch.toLowerCase());
}

function isAsciiCodePoint(ch: string): boolean {
  return (ch.codePointAt(0) ?? 0) <= 0x7f;
}

function isWordBoundary(chars: readonly string[], pos: number): boolean {
  return pos === 0 || !ALNUM_CHAR_RE.test(chars[pos - 1]);
}

function isWordEnd(chars: readonly string[], end: number): boolean {
  return end >= chars.length || !ALNUM_CHAR_RE.test(chars[end]);
}

function sliceEquals(
  haystack: readonly string[],
  start: number,
  needle: readonly string[],
): boolean {
  for (let i = 0; i < needle.length; i += 1) {
    if (haystack[start + i] !== needle[i]) return false;
  }
  return true;
}

/**
 * 匹配命令名、别名或参数候选值（大小写不敏感，与 Rust `moc_protocol::commands::match_command_text` 对齐）。
 *
 * 层级：精确 (0) > 前缀 (1) > 词边界连续子串 (2) > 普通连续子串 (3) > 词边界锚定子序列 (4)。
 */
export function matchCommandText(target: string, query: string): TextMatch | null {
  const q = lowerCodePoints(query);
  if (q.length === 0) return { tier: 0, secondary: 0, indices: [] };
  const t = lowerCodePoints(target);
  const m = q.length;
  const n = t.length;
  if (m > n) return null;

  if (sliceEquals(t, 0, q)) {
    return {
      tier: n === m ? 0 : 1,
      secondary: 0,
      indices: Array.from({ length: m }, (_, i) => i),
    };
  }

  let firstSubstring = -1;
  for (let pos = 1; pos <= n - m; pos += 1) {
    if (sliceEquals(t, pos, q)) {
      if (isWordBoundary(t, pos)) {
        return {
          tier: 2,
          secondary: pos,
          indices: Array.from({ length: m }, (_, i) => pos + i),
        };
      }
      if (firstSubstring < 0) firstSubstring = pos;
    }
  }
  if (firstSubstring >= 0) {
    return {
      tier: 3,
      secondary: firstSubstring,
      indices: Array.from({ length: m }, (_, i) => firstSubstring + i),
    };
  }

  if (m < 2) return null;

  let bestSecondary = Number.POSITIVE_INFINITY;
  let bestIndices: number[] | null = null;
  for (let start = 0; start <= n - m; start += 1) {
    if (t[start] !== q[0] || !isWordBoundary(t, start)) continue;
    const indices: number[] = [start];
    let cursor = start + 1;
    let ok = true;
    for (let qi = 1; qi < m; qi += 1) {
      const targetChar = q[qi];
      let firstHit = -1;
      let boundaryHit = -1;
      for (let idx = cursor; idx < n; idx += 1) {
        if (t[idx] === targetChar) {
          if (isWordBoundary(t, idx)) {
            boundaryHit = idx;
            break;
          }
          if (firstHit < 0) firstHit = idx;
        }
      }
      const picked = boundaryHit >= 0 ? boundaryHit : firstHit;
      if (picked < 0) {
        ok = false;
        break;
      }
      indices.push(picked);
      cursor = picked + 1;
    }
    if (!ok) continue;
    let nonBoundary = 0;
    for (const idx of indices) {
      if (!isWordBoundary(t, idx)) nonBoundary += 1;
    }
    const span = Math.min(indices[m - 1] - indices[0], 0xff);
    const secondary = (Math.min(nonBoundary, 0xff) << 16) | (span << 8) | Math.min(start, 0xff);
    if (secondary < bestSecondary) {
      bestSecondary = secondary;
      bestIndices = indices;
    }
  }
  return bestIndices ? { tier: 4, secondary: bestSecondary, indices: bestIndices } : null;
}

/**
 * 匹配命令或参数描述文本（大小写不敏感，仅连续子串匹配，与 Rust `match_description_text` 对齐）。
 *
 * - 1 字符纯 ASCII 不匹配描述；
 * - 2 字符纯 ASCII 仅匹配独立完整词（如 `/ui` 命中 `"UI"`，`/an` 不误撞 `"and"`）；
 * - ≥3 字符纯 ASCII 或含非 ASCII（如中文 `/压缩`）支持词边界优先的连续子串匹配。
 */
export function matchDescriptionText(description: string, query: string): TextMatch | null {
  const q = lowerCodePoints(query);
  const m = q.length;
  if (m === 0) return null;
  const allAscii = q.every(isAsciiCodePoint);
  if (allAscii && m === 1) return null;
  const d = lowerCodePoints(description);
  const n = d.length;
  if (m > n) return null;

  if (allAscii && m === 2) {
    for (let pos = 0; pos <= n - m; pos += 1) {
      if (sliceEquals(d, pos, q) && isWordBoundary(d, pos) && isWordEnd(d, pos + m)) {
        return {
          tier: 2,
          secondary: pos,
          indices: Array.from({ length: m }, (_, i) => pos + i),
        };
      }
    }
    return null;
  }

  let firstSubstring = -1;
  for (let pos = 0; pos <= n - m; pos += 1) {
    if (sliceEquals(d, pos, q)) {
      if (isWordBoundary(d, pos)) {
        return {
          tier: 2,
          secondary: pos,
          indices: Array.from({ length: m }, (_, i) => pos + i),
        };
      }
      if (firstSubstring < 0) firstSubstring = pos;
    }
  }
  return firstSubstring >= 0
    ? {
        tier: 3,
        secondary: firstSubstring,
        indices: Array.from({ length: m }, (_, i) => firstSubstring + i),
      }
    : null;
}

type MatchRank = readonly [
  domain: number,
  tier: number,
  isAlias: number,
  secondary: number,
  order: number,
];

function compareTuple(a: readonly number[], b: readonly number[]): number {
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return a[i] - b[i];
  }
  return 0;
}

type ScoredSlashCommand = {
  command: SlashCommand;
  rank: MatchRank;
  titleMatches?: number[];
  aliasMatches?: Record<string, number[]>;
  descriptionMatches?: number[];
};

function scoreSlashCommands(
  commands: readonly SlashCommand[],
  query: string,
  features?: Record<string, boolean>,
): ScoredSlashCommand[] {
  const visible = commands.filter((command) => !isCommandFlagDisabled(command, features));
  if (query.length === 0) {
    return visible.map((command, order) => ({
      command,
      rank: [0, 0, 0, 0, order],
    }));
  }

  const scored: ScoredSlashCommand[] = [];
  for (let order = 0; order < visible.length; order += 1) {
    const command = visible[order];
    const nameMatch = matchCommandText(command.name, query);
    const descMatch = command.description ? matchDescriptionText(command.description, query) : null;

    let bestRank: MatchRank | null = nameMatch
      ? [0, nameMatch.tier, 0, nameMatch.secondary, order]
      : null;
    let aliasMatches: Record<string, number[]> | undefined;
    for (const alias of command.aliases ?? []) {
      const am = matchCommandText(alias, query);
      if (!am) continue;
      aliasMatches ??= {};
      aliasMatches[alias] = am.indices.map((i) => i + 1);
      const aliasRank: MatchRank = [0, am.tier, 1, am.secondary, order];
      if (!bestRank || compareTuple(aliasRank, bestRank) < 0) {
        bestRank = aliasRank;
      }
    }

    if (!bestRank && descMatch) {
      bestRank = [1, descMatch.tier, 0, descMatch.secondary, order];
    }
    if (!bestRank) continue;

    scored.push({
      command,
      rank: bestRank,
      titleMatches: nameMatch ? nameMatch.indices.map((i) => i + 1) : undefined,
      aliasMatches,
      descriptionMatches: descMatch?.indices,
    });
  }
  scored.sort((a, b) => compareTuple(a.rank, b.rank));
  return scored;
}

/**
 * 识别光标处的斜杠命令触发区间：
 * - Bash 模式（`!` 开头）不触发；
 * - 允许在整条输入开头（如 `/sw| 已有正文`）直接触发；
 * - 也允许在已有正文的空白之后（如 `重构 auth /sw|` 或换行后 `/pl|`、`/计划|`）直接输入 `/搜索词` 触发，
 *   但排除路径/URL/内联比值（前一个字符非空白，或紧跟 `/`、`:`）；
 * - 已有开头命令（如 `/plan 重构 /sw|`）时，正文内不再弹出斜杠命令补全，避免误造嵌套命令。
 */
export function findSlashTrigger(
  text: string,
  cursor: number,
  commands: readonly SlashCommand[],
): SlashTrigger | null {
  if (text.startsWith("!")) return null;
  const pos = Math.min(Math.max(cursor, 0), text.length);
  const before = text.slice(0, pos);
  const match = SLASH_TRIGGER_RE.exec(before);
  if (!match) return null;

  const sep = match[1];
  const token = match[2];
  const query = match[3];
  const start = pos - token.length;
  // 若紧跟光标后的仍是路径/技能分隔符（`/`、`:`），属于路径或 URI 而非斜杠命令。
  const nextChar = text[pos];
  if (nextChar === "/" || nextChar === ":") return null;

  const leading = text.slice(0, start);
  const atStart = /^[ \t]*$/.test(leading);

  if (!atStart) {
    // 若草稿开头已是注册斜杠命令，禁止在正文里再触发第二条命令（避免嵌套命令）。
    const headMatch = /^[ \t]*\/([\w-]+)(?=$|\s)/.exec(text);
    if (
      headMatch &&
      commands.some((item) => item.name === headMatch[1] || item.aliases?.includes(headMatch[1]))
    ) {
      return null;
    }
  }

  const remaining = `${leading}${text.slice(pos)}`.trim();
  const hasBody = remaining.length > 0;
  return {
    start,
    end: pos,
    query,
    atStart,
    hasBody,
    precededByNewline: sep === "\n" || sep === "\r",
  };
}

/** 补全候选：按光标处触发区间匹配命令名、别名与描述（分级模糊匹配）；flag 关闭的不提示。 */
export function slashMatches(
  text: string,
  commands: SlashCommand[],
  features?: Record<string, boolean>,
  cursor?: number,
): SlashCommand[] {
  const trigger =
    cursor === undefined
      ? SLASH_QUERY_CHAR_RE.test(text)
        ? { query: text.slice(1) }
        : null
      : findSlashTrigger(text, cursor, commands);
  if (!trigger) return [];
  return scoreSlashCommands(commands, trigger.query, features).map((item) => item.command);
}

/** 从草稿中剥离触发片段，并清理因此多出的多余空格，同时返回剥离后的正文与原位置映射。 */
export function stripTriggerFromDraft(
  text: string,
  trigger: SlashTrigger,
): { body: string; caret: number } {
  let before = text.slice(0, trigger.start);
  let after = text.slice(trigger.end);

  if (trigger.atStart) {
    // 开头位置剥离 `/xxx` 时连带清理紧贴其后的多余水平空格（保留换行）。
    after = after.replace(/^[ \t]+/, "");
    return { body: `${before}${after}`, caret: before.length };
  }

  // 非开头位置：若触发片段前后均为水平空格，或位于行尾/文末，吞掉触发前一个多余空格；
  // 位于独立行首（前为换行）且在文末时一并回收该换行。
  if (!trigger.precededByNewline && /[ \t]$/.test(before)) {
    if (after.length === 0 || /^[ \t\r\n]/.test(after)) {
      before = before.slice(0, -1);
    }
  } else if (trigger.precededByNewline && before.endsWith("\n") && after.length === 0) {
    before = before.slice(0, -1);
  }
  const body = `${before}${after}`;
  return { body, caret: before.length };
}

/**
 * 在已有草稿的上下文中插入/前置命令头部（如 `/swarm `、`/plan `、`/grill deep `）：
 * - 先剥离光标处的 `/xxx` 触发片段；
 * - 若有正文，把命令头前置到草稿开头，确保命令头与正文之间有且仅有一个空格（正文以换行开头则保留换行）；
 * - 若原本在正文中间或末尾触发，且命令不再需要紧接着选后续子参数，光标按原相对偏移留在正文原位置（用户可继续打字或直接回车）。
 */
export function applySlashCommandPrefix(
  text: string,
  trigger: SlashTrigger,
  commandPrefix: string,
  options?: { keepCaretInBody?: boolean },
): { text: string; caret: number } {
  const trimmedHeader = commandPrefix.trimEnd();
  if (!trigger.hasBody) {
    return { text: commandPrefix, caret: commandPrefix.length };
  }

  const stripped = stripTriggerFromDraft(text, trigger);
  const leadingWsMatch = /^[ \t]*/.exec(stripped.body);
  const leadingWsLen = leadingWsMatch ? leadingWsMatch[0].length : 0;
  const bodyWithoutLeadingSpaces = stripped.body.slice(leadingWsLen);

  if (bodyWithoutLeadingSpaces.length === 0) {
    return { text: commandPrefix, caret: commandPrefix.length };
  }

  const sep = bodyWithoutLeadingSpaces.startsWith("\n") ? "" : " ";
  const nextText = `${trimmedHeader}${sep}${bodyWithoutLeadingSpaces}`;
  const headerLen = trimmedHeader.length + sep.length;

  if (options?.keepCaretInBody && !trigger.atStart) {
    const bodyCaret = Math.max(0, stripped.caret - leadingWsLen);
    return { text: nextText, caret: headerLen + bodyCaret };
  }
  return { text: nextText, caret: headerLen };
}

/** 参数列表/分支是否接受自由正文（用于判断已有正文或附件时命令能否包裹草稿）。 */
function paramsAcceptBody(params: readonly CommandParamMeta[] | undefined): boolean {
  if (!params?.length) return false;
  for (const param of params) {
    if (param.kind === "text" || param.acceptsText) return true;
    if (param.choices?.some((choice) => paramsAcceptBody(choice.params))) return true;
  }
  return false;
}

/** 命令是否可包裹当前输入框正文发送/执行（如 `/swarm`、`/plan`、`/grill`、`/goal`、`/ask`、`/btw`、`/compact`）。 */
export function commandAcceptsBody(command: SlashCommand): boolean {
  const params = effectiveCommandParams(command);
  if (params.length > 0) return paramsAcceptBody(params);
  // 插件命令仅有 usage 且非空时视为接受正文参数。
  return Boolean(command.plugin && command.usage);
}

/**
 * 选项 A：当输入框已有正文时，无参只读/弹窗/就地配置类命令（不切换会话、不覆盖草稿）
 * 可在选中时直接执行并剥离刚键入的 `/xxx`，保留原有草稿和附件。
 */
const DRAFT_PRESERVING_INSTANT_BUILTINS = new Set([
  "model",
  "engine",
  "clm-experimental",
  "confirm-plan",
  "context",
  "tools",
  "usage",
  "agents",
  "jobs",
  "mcp",
  "plugins",
  "settings",
  "features",
  "help",
  "doctor",
  "monitor",
  "debuginfo",
  "session",
  "export",
]);

/** 已有正文时，该命令是否属于「无参就地执行且保留草稿」类别（例如 `/model`、`/context`、`/tools`）。 */
export function isDraftPreservingInstantCommand(command: SlashCommand): boolean {
  if (command.plugin) return false;
  if (commandAcceptsBody(command)) return false;
  return DRAFT_PRESERVING_INSTANT_BUILTINS.has(command.name);
}

/** 已有正文时，带子菜单的非正文配置/只读命令（选中叶子即就地执行并保留草稿）。 */
export function isDraftPreservingSubmenuCommand(command: SlashCommand): boolean {
  if (command.plugin) return false;
  return (
    command.name === "autonomy" ||
    command.name === "permission" ||
    command.name === "usage" ||
    command.name === "mcp" ||
    command.name === "plugins"
  );
}

/** 已有正文时，某条子菜单项（如 `/autonomy dont_ask`、`/mcp reconnect`）是否属于「直接执行且保留草稿」。 */
export function isDraftPreservingSubAction(command: SlashCommand, action: SubmenuAction): boolean {
  if (command.plugin) return false;
  if (action.acceptsBody) return false;
  return isDraftPreservingSubmenuCommand(command);
}

/** 检测自由文本参数首 token 是否为另一条已注册斜杠命令（忽略路径 `/a/b` 与技能 `/skill:foo`）。 */
export function findNestedCommand(args: string, commands: SlashCommand[]): string | null {
  const first = args.trimStart().split(/\s+/, 1)[0];
  if (!first?.startsWith("/")) return null;
  const name = first.slice(1);
  if (!name || name.includes("/") || name.includes(":")) return null;
  const hit = commands.find((item) => item.name === name || item.aliases?.includes(name));
  return hit ? hit.name : null;
}

/** 规范命令分组顺序（与后端 `CommandGroup` 顺序一致）。 */
const GROUP_ORDER = ["session", "mode", "context", "agents", "plugins", "ui"] as const;

const GROUP_LABEL: Record<string, MsgKey> = {
  session: "cmd.group.session",
  mode: "cmd.group.mode",
  context: "cmd.group.context",
  agents: "cmd.group.agents",
  plugins: "cmd.group.plugins",
  ui: "cmd.group.ui",
};

const SANDBOX_CHOICES: { id: SessionPermission; desc: MsgKey }[] = [
  { id: "full", desc: "perm.full_desc" },
  { id: "yolo", desc: "perm.yolo_desc" },
  { id: "workspace", desc: "perm.workspace_desc" },
  { id: "workspace_only", desc: "perm.workspace_only_desc" },
];

const AUTONOMY_LABEL: Record<SessionAutonomy, MsgKey> = {
  default: "autonomy.default",
  dont_ask: "autonomy.dont_ask",
  unattended: "autonomy.unattended",
};

export const PERMISSION_LABEL: Record<SessionPermission, MsgKey> = {
  full: "perm.full",
  yolo: "perm.yolo",
  workspace: "perm.workspace",
  workspace_only: "perm.workspace_only",
};

const GRILL_LABEL: Record<GrillIntensity, MsgKey> = {
  off: "grill.level.off",
  quick: "grill.level.quick",
  balanced: "grill.level.balanced",
  deep: "grill.level.deep",
};

const CONFLICT_PRIORITY: readonly SessionConflictTag[] = [
  "swarm_member",
  "swarm_active",
  "swarm_stale",
  "plan_active",
  "goal_active",
  "goal_unfinished",
  "fusion_pending",
  "engine_locked",
];

const REQUIREMENT_PRIORITY: readonly SessionRequirementTag[] = [
  "session",
  "swarm_active",
  "swarm_present",
  "plan_active",
  "plan_present",
  "grill_active",
  "goal_exists",
  "goal_editable",
  "goal_active",
  "goal_resumable",
  "active_work",
];

export type ChoiceStatusTone = "success" | "warn" | "destructive" | "muted";

export type CommandContext = {
  isDraft: boolean;
  promptRunning: boolean;
  skillsWorking: boolean;
  readOnly?: boolean;
  swarmActive?: boolean;
  swarmPresent?: boolean;
  swarmMember?: boolean;
  swarmStale?: boolean;
  planActive?: boolean;
  planPresent?: boolean;
  grill?: GrillIntensity;
  grillActive?: boolean;
  goalExists?: boolean;
  goalActive?: boolean;
  goalUnfinished?: boolean;
  goalResumable?: boolean;
  fusionPending?: boolean;
  engineLocked?: boolean;
  activeWork?: boolean;
  autonomy?: SessionAutonomy;
  permission?: SessionPermission;
  permissionModes?: SessionPermission[];
  mcpServers?: McpServerInfo[];
  /** 输入框中除去当前斜杠触发片段外是否已有正文内容。 */
  hasDraftBody?: boolean;
};

export type GateFailure =
  | { kind: "skills"; reason: string; toast: string }
  | { kind: "flag"; reason: string; toast: string }
  | { kind: "session"; reason: string; toast: string }
  | { kind: "conflict"; tag: SessionConflictTag; reason: string; toast: string }
  | { kind: "running"; reason: string; toast: string }
  | { kind: "requirement"; tag: SessionRequirementTag; reason: string; toast: string };

const GATE_PRIORITY: Record<GateFailure["kind"], number> = {
  skills: 0,
  flag: 1,
  session: 2,
  conflict: 3,
  running: 4,
  requirement: 5,
};

function pickHighestPriorityFailure(failures: GateFailure[]): GateFailure {
  let best = failures[0];
  for (let i = 1; i < failures.length; i += 1) {
    const candidate = failures[i];
    const diff = GATE_PRIORITY[candidate.kind] - GATE_PRIORITY[best.kind];
    if (diff < 0) {
      best = candidate;
    } else if (diff === 0 && candidate.kind === "conflict" && best.kind === "conflict") {
      if (CONFLICT_PRIORITY.indexOf(candidate.tag) < CONFLICT_PRIORITY.indexOf(best.tag)) {
        best = candidate;
      }
    } else if (diff === 0 && candidate.kind === "requirement" && best.kind === "requirement") {
      if (REQUIREMENT_PRIORITY.indexOf(candidate.tag) < REQUIREMENT_PRIORITY.indexOf(best.tag)) {
        best = candidate;
      }
    }
  }
  return best;
}

export type CommandEntry = {
  command: SlashCommand;
  groupKey: string;
  groupLabel: string;
  /** 仅当本项是所属分组首项且处于未搜索态时为 true。 */
  showGroupHeading: boolean;
  disabledReason: string | null;
  /** `/name` 中命中查询词的字符下标（含前导 `/` 偏移）。 */
  titleMatches?: number[];
  /** 命中的别名各自的高亮下标映射（键为裸别名，值为含前导 `/` 偏移的码点下标）。 */
  aliasMatches?: Record<string, number[]>;
  /** 命令描述中命中查询词的字符下标。 */
  descriptionMatches?: number[];
};

export type CommandTrailing = { kind: "submenu"; currentValue?: string };

export type ResolvedChoice = {
  value: string;
  label: string;
  description: string;
  current?: boolean;
  statusTone?: ChoiceStatusTone;
  params?: CommandParamMeta[];
  conflicts?: SessionConflictTag[];
  requires?: SessionRequirementTag[];
  availableDuringTask?: boolean | null;
  disabledReason?: string | null;
};

export type SubmenuAction = {
  key: string;
  label: string;
  /** 子命令 / 字面值用等宽字，动作文案用正文 sans。 */
  mono?: boolean;
  description: string;
  /** 选中后写入输入框的文本（需继续填文本时含尾随空格，叶子动作不带尾随空格）。 */
  fillText: string;
  /** 选中填充后是否关闭补全菜单（叶子动作 true，继续填后续参数 false）。 */
  closeMenu: boolean;
  /** 为混合命令选择直接输入自由文本时，跳过子命令下拉直接进文本引导。 */
  preferHint?: boolean;
  current?: boolean;
  statusTone?: ChoiceStatusTone;
  nextParam?: { name: string; required: boolean };
  nested?: boolean;
  /** 该子动作是否包裹已有正文（而非无正文叶子命令）。 */
  acceptsBody?: boolean;
  /** 该子动作或自由文本分支在当前上下文下不可用的原因。 */
  disabledReason?: string | null;
};

export type SubmenuSection = {
  key: string;
  heading?: string;
  items: SubmenuAction[];
};

export type Stage2ChoiceItem = {
  key: string;
  value: string;
  label: string;
  description: string;
  matches: number[];
  /** 参数描述中命中查询词的码点下标。 */
  descriptionMatches?: number[];
  fillText: string;
  closeMenu: boolean;
  current?: boolean;
  statusTone?: ChoiceStatusTone;
  nextParam?: { name: string; required: boolean };
  /** 该参数分支是否允许后面继续携带已有正文。 */
  acceptsBody?: boolean;
  /** 不可用时保留展示并置灰，展示具体原因。 */
  disabledReason?: string | null;
};

export type Stage2State =
  | {
      kind: "choices";
      command: SlashCommand;
      param: CommandParamMeta;
      commandPath: string;
      /** 选中阶段二参数时替换的文本前缀结束位置（等于当前光标位置），其后正文保持原样。 */
      replaceEnd: number;
      items: Stage2ChoiceItem[];
      acceptsText: boolean;
      /** 是否默认高亮首个可用子命令；可选参数留空或混合命令自由文本态为 false（Enter 直接放行默认/文本）。 */
      autoHighlightFirst: boolean;
      /** 可选参数留空直接执行默认分支时的禁用原因；必填参数或可用时为 null/undefined。 */
      defaultDisabledReason?: string | null;
      ghostPlaceholder?: string;
    }
  | {
      kind: "hint";
      command: SlashCommand;
      commandPath: string;
      param?: CommandParamMeta;
      legacyUsage?: string;
      required: boolean;
      empty: boolean;
      missingRequired: boolean;
      ghostPlaceholder?: string;
      emptyDynamicNotice?: string;
      disabledReason?: string | null;
    };

export type CommandBranchKind = "default" | "choice" | "text" | "scalar" | "legacy";

/** 单一事实来源的命令调用解析与门控裁决结果（提交执行与胶囊态共用）。 */
export type CommandInvocation = {
  command: SlashCommand;
  typedName: string;
  rawArgs: string;
  branchKind: CommandBranchKind;
  choicePath: string[];
  trailingText: string;
  nestedCommand: string | null;
  missingRequiredParam: string | null;
  invalidArgsMessage: string | null;
  gateFailure: GateFailure | null;
  /** 胶囊警示态用的简短不可用原因（不含「必填尚未输入」这一正常输入中态）。 */
  invalidReason: string | null;
  /** 提交拦截时的完整 toast 提示（null 表示校验通过、允许执行）。 */
  errorToast: string | null;
  /** 本次调用是否接受图片/文件附件（仅发提示分支为 true）。 */
  acceptsAttachments: boolean;
  /** 提示发送分支提取出的正文内容。 */
  promptText: string;
};

/** 按固定优先级返回冲突声明列表中第一个命中的会话模式标签。 */
export function firstSessionConflict(
  tags: readonly SessionConflictTag[] | undefined,
  ctx: CommandContext,
  options?: { allowExitPlan?: boolean },
): SessionConflictTag | null {
  if (!tags?.length) return null;
  const matches = (tag: SessionConflictTag): boolean => {
    switch (tag) {
      case "swarm_member":
        return Boolean(ctx.swarmMember);
      case "swarm_active":
        return Boolean(ctx.swarmActive);
      case "swarm_stale":
        return Boolean(ctx.swarmStale);
      case "plan_active":
        return Boolean(ctx.planActive);
      case "goal_active":
        return Boolean(ctx.goalActive && !(options?.allowExitPlan && ctx.planActive));
      case "goal_unfinished":
        return Boolean(ctx.goalUnfinished || ctx.goalActive || ctx.goalResumable);
      case "fusion_pending":
        return Boolean(ctx.fusionPending);
      case "engine_locked":
        return Boolean(ctx.engineLocked);
    }
  };
  for (const tag of CONFLICT_PRIORITY) {
    if (tags.includes(tag) && matches(tag)) return tag;
  }
  return null;
}

/** 按固定优先级返回正向前提声明列表中第一个未满足的标签。 */
export function firstSessionRequirement(
  tags: readonly SessionRequirementTag[] | undefined,
  ctx: CommandContext,
): SessionRequirementTag | null {
  if (!tags?.length) return null;
  const satisfied = (tag: SessionRequirementTag): boolean => {
    switch (tag) {
      case "session":
        return !ctx.isDraft;
      case "swarm_active":
        return Boolean(ctx.swarmActive);
      case "swarm_present":
        return Boolean(ctx.swarmPresent || ctx.swarmActive);
      case "plan_active":
        return Boolean(ctx.planActive);
      case "plan_present":
        return Boolean(ctx.planPresent);
      case "grill_active":
        return Boolean(ctx.grillActive || (ctx.planActive && ctx.grill && ctx.grill !== "off"));
      case "goal_exists":
        return Boolean(ctx.goalExists || ctx.goalActive || ctx.goalUnfinished || ctx.goalResumable);
      case "goal_editable":
        return Boolean(ctx.goalUnfinished || ctx.goalActive || ctx.goalResumable);
      case "goal_active":
        return Boolean(ctx.goalActive);
      case "goal_resumable":
        return Boolean(ctx.goalResumable);
      case "active_work":
        return Boolean(ctx.activeWork || ctx.promptRunning);
    }
  };
  for (const tag of REQUIREMENT_PRIORITY) {
    if (tags.includes(tag) && !satisfied(tag)) return tag;
  }
  return null;
}

/** 菜单行禁用原因（冲突类，面向 CommandMenu / Submenu / ArgMenu / ChipEditor）。 */
export function conflictDisabledReason(tag: SessionConflictTag): string {
  switch (tag) {
    case "swarm_member":
      return t("cmd.disabled_swarm_member");
    case "swarm_active":
      return t("cmd.disabled_swarm_active");
    case "swarm_stale":
      return t("cmd.disabled_swarm_stale");
    case "plan_active":
      return t("cmd.disabled_plan_active");
    case "goal_active":
      return t("cmd.disabled_goal_active");
    case "goal_unfinished":
      return t("cmd.disabled_goal_unfinished");
    case "fusion_pending":
      return t("cmd.disabled_fusion_pending");
    case "engine_locked":
      return t("cmd.disabled_engine_locked");
  }
}

/** 菜单行禁用原因（正向前提缺失类）。 */
export function requirementDisabledReason(tag: SessionRequirementTag): string {
  switch (tag) {
    case "session":
      return t("cmd.disabled_req_session");
    case "swarm_active":
      return t("cmd.disabled_req_swarm_active");
    case "swarm_present":
      return t("cmd.disabled_req_swarm_present");
    case "goal_exists":
      return t("cmd.disabled_req_goal_exists");
    case "goal_editable":
      return t("cmd.disabled_req_goal_editable");
    case "goal_active":
      return t("cmd.disabled_req_goal_active");
    case "goal_resumable":
      return t("cmd.disabled_req_goal_resumable");
    case "plan_active":
      return t("cmd.disabled_req_plan_active");
    case "plan_present":
      return t("cmd.disabled_req_plan_present");
    case "grill_active":
      return t("cmd.disabled_req_grill_active");
    case "active_work":
      return t("cmd.disabled_req_active_work");
  }
}

/** 提交拦截提示（冲突类，面向 toast）。 */
export function conflictToastMessage(name: string, tag: SessionConflictTag): string {
  switch (tag) {
    case "swarm_member":
      return t("slash.conflict_swarm_member", { name });
    case "swarm_active":
      return t("slash.conflict_swarm_active", { name });
    case "swarm_stale":
      return t("slash.conflict_swarm_stale", { name });
    case "plan_active":
      return t("slash.conflict_plan_active", { name });
    case "goal_active":
      return t("slash.conflict_goal_active", { name });
    case "goal_unfinished":
      return t("slash.conflict_goal_unfinished", { name });
    case "fusion_pending":
      return t("slash.conflict_fusion_pending", { name });
    case "engine_locked":
      return t("slash.conflict_engine_locked", { name });
  }
}

/** 提交拦截提示（正向前提缺失类，面向 toast）。 */
export function requirementToastMessage(name: string, tag: SessionRequirementTag): string {
  switch (tag) {
    case "session":
      return t("slash.requires_session", { name });
    case "swarm_active":
      return t("slash.requires_swarm_active", { name });
    case "swarm_present":
      return t("slash.requires_swarm_present", { name });
    case "goal_exists":
      return t("slash.requires_goal_exists", { name });
    case "goal_editable":
      return t("slash.requires_goal_editable", { name });
    case "goal_active":
      return t("slash.requires_goal_active", { name });
    case "goal_resumable":
      return t("slash.requires_goal_resumable", { name });
    case "plan_active":
      return t("slash.requires_plan_active", { name });
    case "plan_present":
      return t("slash.requires_plan_present", { name });
    case "grill_active":
      return t("slash.requires_grill_active", { name });
    case "active_work":
      return t("slash.requires_active_work", { name });
  }
}

/** 评估单条分支（默认、子命令或自由文本）的门控失败原因（冲突 > 运行态 > 前提缺失）。 */
function evaluateBranchGate(params: {
  command: SlashCommand;
  targetName: string;
  conflicts?: readonly SessionConflictTag[];
  requires?: readonly SessionRequirementTag[];
  availableDuringTask?: boolean | null;
  grillChoice?: string;
  isTextBranch?: boolean;
  ctx: CommandContext;
  allowExitPlan?: boolean;
}): GateFailure | null {
  const {
    command,
    targetName,
    conflicts,
    requires,
    availableDuringTask,
    grillChoice,
    isTextBranch,
    ctx,
    allowExitPlan,
  } = params;
  const conflict = firstSessionConflict(conflicts, ctx, { allowExitPlan });
  if (conflict) {
    return {
      kind: "conflict",
      tag: conflict,
      reason: conflictDisabledReason(conflict),
      toast: conflictToastMessage(targetName, conflict),
    };
  }
  const grillNeedsEnterPlanWhileBusy =
    !command.plugin &&
    command.name === "grill" &&
    !ctx.planActive &&
    ctx.promptRunning &&
    grillChoice !== "off";
  if ((availableDuringTask === false && ctx.promptRunning) || grillNeedsEnterPlanWhileBusy) {
    return {
      kind: "running",
      reason: t("cmd.disabled_running"),
      toast:
        !command.plugin && command.name === "swarm" && isTextBranch
          ? t("sw.idle")
          : t("slash.running", { name: targetName }),
    };
  }
  if (!command.plugin && command.name === "swarm" && isTextBranch && ctx.readOnly) {
    return {
      kind: "running",
      reason: t("sw.readonly"),
      toast: t("sw.idle"),
    };
  }
  const missing = firstSessionRequirement(requires, ctx);
  if (missing) {
    return {
      kind: "requirement",
      tag: missing,
      reason: requirementDisabledReason(missing),
      toast: requirementToastMessage(targetName, missing),
    };
  }
  return null;
}

/** 评估命令顶层静态门控（不含分支聚合）。 */
function evaluateCommandTopGate(
  command: SlashCommand,
  ctx: CommandContext,
  features?: Record<string, boolean>,
  options?: { allowExitPlan?: boolean },
): GateFailure | null {
  if (ctx.skillsWorking) {
    return {
      kind: "skills",
      reason: t("cmd.disabled_skills"),
      toast: t("slash.skills_busy"),
    };
  }
  if (isCommandFlagDisabled(command, features)) {
    const message = t("slash.flag_disabled", { name: command.name, flag: command.flag ?? "" });
    return { kind: "flag", reason: message, toast: message };
  }
  if (command.needsSession && ctx.isDraft) {
    return {
      kind: "session",
      reason: t("cmd.disabled_session"),
      toast:
        !command.plugin && command.name === "compact"
          ? t("slash.compact_empty")
          : t("slash.needs_session", { name: command.name }),
    };
  }
  if (!command.plugin && command.name === "boost" && ctx.readOnly) {
    return { kind: "running", reason: t("hd.readonly"), toast: t("hd.readonly") };
  }
  if (command.availableDuringTask === false && ctx.promptRunning) {
    return {
      kind: "running",
      reason: t("cmd.disabled_running"),
      toast: t("slash.running", { name: command.name }),
    };
  }
  const conflict = firstSessionConflict(command.conflicts, ctx, {
    allowExitPlan: options?.allowExitPlan ?? (!command.plugin && command.name === "plan"),
  });
  if (conflict) {
    return {
      kind: "conflict",
      tag: conflict,
      reason: conflictDisabledReason(conflict),
      toast: conflictToastMessage(command.name, conflict),
    };
  }
  const missing = firstSessionRequirement(command.requires, ctx);
  if (missing) {
    return {
      kind: "requirement",
      tag: missing,
      reason: requirementDisabledReason(missing),
      toast: requirementToastMessage(command.name, missing),
    };
  }
  return null;
}

/** 留空执行默认分支在当前上下文下不可用的原因（子菜单与胶囊编辑器共用）。 */
export function defaultActionDisabledReason(
  command: SlashCommand,
  param: CommandParamMeta,
  ctx: CommandContext,
): string | null {
  return (
    evaluateBranchGate({
      command,
      targetName: command.name,
      conflicts: param.defaultConflicts,
      requires: param.defaultRequires,
      availableDuringTask: param.defaultAvailableDuringTask,
      ctx,
      allowExitPlan: !command.plugin && command.name === "plan",
    })?.reason ?? null
  );
}

/**
 * 当前上下文下该命令不可用的原因；返回 null 表示可用。
 *
 * 对分支型命令（根参数为 `choice` / `dynamic`），若其全部可执行分支（默认、文本、全部候选）
 * 在当前状态下均不可用，则聚合最高优先级的失败原因（冲突 > 运行中 > 前提缺失）向上置灰主命令。
 */
export function commandDisabledReason(command: SlashCommand, ctx: CommandContext): string | null {
  const top = evaluateCommandTopGate(command, ctx);
  if (top) return top.reason;

  const root = command.params?.[0];
  if (root && (root.kind === "choice" || root.kind === "dynamic")) {
    const failures: GateFailure[] = [];
    let branchCount = 0;

    if (!root.required) {
      branchCount += 1;
      const fail = evaluateBranchGate({
        command,
        targetName: command.name,
        conflicts: root.defaultConflicts,
        requires: root.defaultRequires,
        availableDuringTask: root.defaultAvailableDuringTask,
        ctx,
        allowExitPlan: !command.plugin && command.name === "plan",
      });
      if (!fail) return null;
      failures.push(fail);
    }

    if (root.acceptsText) {
      branchCount += 1;
      const fail = evaluateBranchGate({
        command,
        targetName: command.name,
        conflicts: root.textConflicts,
        requires: root.textRequires,
        availableDuringTask: root.textAvailableDuringTask,
        isTextBranch: true,
        ctx,
      });
      if (!fail) return null;
      failures.push(fail);
    }

    const choices = resolveParamChoices(command, root, ctx);
    for (const choice of choices) {
      branchCount += 1;
      const fail = evaluateBranchGate({
        command,
        targetName: `${command.name} ${choice.value}`,
        conflicts: choice.conflicts,
        requires: choice.requires,
        availableDuringTask: choice.availableDuringTask,
        grillChoice: !command.plugin && command.name === "grill" ? choice.value : undefined,
        ctx,
        allowExitPlan: !command.plugin && command.name === "grill" && choice.value === "off",
      });
      if (!fail) return null;
      failures.push(fail);
    }

    if (branchCount > 0 && failures.length === branchCount) {
      return pickHighestPriorityFailure(failures).reason;
    }
  }

  // 输入框含正文时：允许包裹正文的命令、以及只读/弹窗/就地配置类命令（执行并保留草稿）；
  // 会破坏草稿或仅面向空框的生命周期/主操作命令（如 `/new`、`/close`、`/retry`、`/compact-skills`）置灰提示。
  if (ctx.hasDraftBody) {
    const hasBodySub = hasBodyCompatibleBranch(command, ctx);
    if (
      !hasBodySub &&
      !isDraftPreservingInstantCommand(command) &&
      !isDraftPreservingSubmenuCommand(command)
    ) {
      return t("cmd.disabled_clear_draft_first");
    }
  }

  return null;
}

/** 已有正文时，命令是否存在至少一条当前可用且接受正文的分支。 */
function hasBodyCompatibleBranch(command: SlashCommand, ctx: CommandContext): boolean {
  if (!commandAcceptsBody(command)) return false;
  const root = command.params?.[0];
  if (!root || (root.kind !== "choice" && root.kind !== "dynamic")) {
    return true;
  }
  if (root.acceptsText) {
    const textFail = evaluateBranchGate({
      command,
      targetName: command.name,
      conflicts: root.textConflicts,
      requires: root.textRequires,
      availableDuringTask: root.textAvailableDuringTask,
      isTextBranch: true,
      ctx,
    });
    if (!textFail) return true;
  }
  const choices = resolveParamChoices(command, root, ctx);
  for (const choice of choices) {
    if (!paramsAcceptBody(choice.params)) continue;
    const fail = evaluateBranchGate({
      command,
      targetName: `${command.name} ${choice.value}`,
      conflicts: choice.conflicts,
      requires: choice.requires,
      availableDuringTask: choice.availableDuringTask,
      grillChoice: !command.plugin && command.name === "grill" ? choice.value : undefined,
      ctx,
      allowExitPlan: !command.plugin && command.name === "grill" && choice.value === "off",
    });
    if (!fail) return true;
  }
  return false;
}

/** 一级菜单行尾指示：仅子命令型命令展示 `›`（状态类附可读当前值），参数说明留给二级面板与选中后提示。 */
export function commandTrailing(
  command: SlashCommand,
  ctx: CommandContext,
): CommandTrailing | null {
  const root = command.params?.[0];
  if (!root || (root.kind !== "choice" && (root.kind !== "dynamic" || root.dynamic === "model"))) {
    return null;
  }
  const currentValue =
    !command.plugin && command.name === "autonomy"
      ? t(AUTONOMY_LABEL[ctx.autonomy ?? "default"])
      : !command.plugin && command.name === "permission"
        ? ctx.permission && ctx.permissionModes?.includes(ctx.permission)
          ? t(PERMISSION_LABEL[ctx.permission])
          : undefined
        : !command.plugin && command.name === "grill" && ctx.planActive
          ? t(GRILL_LABEL[ctx.grill ?? "off"])
          : undefined;
  return { kind: "submenu", currentValue };
}

/** 混合命令走自由文本分支时展示的参数名（`/grill` 根参数名为 `level`，自由文本实为 `prompt`）。 */
function textBranchParamName(command: SlashCommand, param: CommandParamMeta): string {
  if (!command.plugin && command.name === "grill" && param.name === "level") {
    return "prompt";
  }
  return param.name;
}

function textBranchParam(command: SlashCommand, param: CommandParamMeta): CommandParamMeta {
  const name = textBranchParamName(command, param);
  return name === param.name ? param : { ...param, name };
}

/** 为一级命令列表生成展示条目：空查询 `/` 时按组聚类，输入过滤词后拍平排序并高亮命中字符。 */
export function buildCommandEntries(
  text: string,
  commands: SlashCommand[],
  features: Record<string, boolean> | undefined,
  ctx: CommandContext,
  cursor?: number,
): CommandEntry[] {
  const trigger =
    cursor === undefined
      ? SLASH_QUERY_CHAR_RE.test(text)
        ? {
            start: 0,
            end: text.length,
            query: text.slice(1),
            atStart: true,
            hasBody: false,
            precededByNewline: false,
          }
        : null
      : findSlashTrigger(text, cursor, commands);
  if (!trigger) return [];
  const effectiveCtx: CommandContext =
    trigger.hasBody && !ctx.hasDraftBody ? { ...ctx, hasDraftBody: true } : ctx;
  const scored = scoreSlashCommands(commands, trigger.query, features);
  if (scored.length === 0) return [];

  if (trigger.query.length === 0) {
    const byGroup = new Map<string, SlashCommand[]>();
    for (const { command } of scored) {
      const key = command.group ?? (command.plugin ? "plugins" : "ui");
      const bucket = byGroup.get(key);
      if (bucket) bucket.push(command);
      else byGroup.set(key, [command]);
    }
    const orderedKeys = [
      ...GROUP_ORDER.filter((key) => byGroup.has(key)),
      ...[...byGroup.keys()].filter((key) => !(GROUP_ORDER as readonly string[]).includes(key)),
    ];
    const entries: CommandEntry[] = [];
    for (const groupKey of orderedKeys) {
      const labelKey = GROUP_LABEL[groupKey];
      const groupLabel = labelKey ? t(labelKey) : groupKey;
      const list = byGroup.get(groupKey) ?? [];
      list.forEach((command, idx) => {
        entries.push({
          command,
          groupKey,
          groupLabel,
          showGroupHeading: idx === 0,
          disabledReason: commandDisabledReason(command, effectiveCtx),
        });
      });
    }
    return entries;
  }

  return scored.map(({ command, titleMatches, aliasMatches, descriptionMatches }) => {
    const groupKey = command.group ?? (command.plugin ? "plugins" : "ui");
    const labelKey = GROUP_LABEL[groupKey];
    return {
      command,
      groupKey,
      groupLabel: labelKey ? t(labelKey) : groupKey,
      showGroupHeading: false,
      disabledReason: commandDisabledReason(command, effectiveCtx),
      titleMatches,
      aliasMatches,
      descriptionMatches,
    };
  });
}

/** 列表初始高亮或跳过不可用项：若存在可用项则返回首个可用项下标，否则回退 0 便于查看不可用原因。 */
export function firstEnabledIndex(entries: CommandEntry[]): number {
  const idx = entries.findIndex((entry) => entry.disabledReason === null);
  return Math.max(idx, 0);
}

/** 按方向步进下一个可用命令下标；若全表均不可用则逐项步进。 */
export function stepEnabledIndex(entries: CommandEntry[], current: number, step: 1 | -1): number {
  const total = entries.length;
  if (total === 0) return 0;
  const hasEnabled = entries.some((entry) => entry.disabledReason === null);
  if (!hasEnabled) return (current + step + total) % total;
  let next = current;
  for (let i = 0; i < total; i += 1) {
    next = (next + step + total) % total;
    if (entries[next].disabledReason === null) return next;
  }
  return current;
}

/** 子菜单 / 阶段二候选首个可用项下标；全项均不可用时返回 -1（避免回车误选中置灰项）。 */
export function firstEnabledOptionIndex(
  items: readonly { disabledReason?: string | null }[],
): number {
  return items.findIndex((item) => !item.disabledReason);
}

/** 子菜单 / 阶段二候选按方向步进下一个可用项下标；全项不可用时返回 -1。 */
export function stepEnabledOptionIndex(
  items: readonly { disabledReason?: string | null }[],
  current: number,
  step: 1 | -1,
): number {
  const total = items.length;
  if (total === 0) return -1;
  if (!items.some((item) => !item.disabledReason)) return -1;
  let next = current < 0 ? (step === 1 ? -1 : 0) : current;
  for (let i = 0; i < total; i += 1) {
    next = (next + step + total) % total;
    if (!items[next].disabledReason) return next;
  }
  return current;
}

function mcpPhaseTone(phase: McpServerPhase): ChoiceStatusTone {
  if (phase === "connected") return "success";
  if (phase === "connecting" || phase === "reconnecting") return "warn";
  if (phase === "failed") return "destructive";
  return "muted";
}

function mcpServerDescription(server: McpServerInfo): string {
  const base =
    server.phase === "connected"
      ? t("cmd.mcp_connected", { n: server.tool_count ?? 0 })
      : server.phase === "connecting"
        ? t("cmd.mcp_connecting")
        : server.phase === "reconnecting"
          ? t("cmd.mcp_reconnecting")
          : server.phase === "failed"
            ? t("cmd.mcp_failed")
            : t("cmd.mcp_disabled");
  if (server.phase === "failed" && server.error) return `${base} · ${server.error}`;
  return server.target ? `${base} · ${server.target}` : base;
}

/** 展开参数的所有静态 + 动态候选，并附加当前生效状态、运行态色阶与当前上下文禁用原因。 */
export function resolveParamChoices(
  command: SlashCommand,
  param: CommandParamMeta,
  ctx: CommandContext,
): ResolvedChoice[] {
  const result: ResolvedChoice[] = [];
  if (param.dynamic === "sandbox_mode") {
    const activePerm = ctx.permission;
    for (const item of SANDBOX_CHOICES) {
      if (!ctx.permissionModes?.includes(item.id)) continue;
      const name = item.id === "workspace_only" ? "workspace-only" : item.id;
      result.push({
        value: name,
        label: name,
        description: t(item.desc),
        current: item.id === activePerm,
        disabledReason: null,
      });
    }
  } else if (param.dynamic === "mcp_server") {
    for (const server of ctx.mcpServers ?? []) {
      result.push({
        value: server.name,
        label: server.name,
        description: mcpServerDescription(server),
        statusTone: mcpPhaseTone(server.phase),
        disabledReason: null,
      });
    }
  }

  for (const choice of param.choices ?? []) {
    const fail = evaluateBranchGate({
      command,
      targetName: `${command.name} ${choice.value}`,
      conflicts: choice.conflicts,
      requires: choice.requires,
      availableDuringTask: choice.availableDuringTask,
      grillChoice: !command.plugin && command.name === "grill" ? choice.value : undefined,
      ctx,
      allowExitPlan: !command.plugin && command.name === "grill" && choice.value === "off",
    });
    const isCurrent =
      !command.plugin && command.name === "autonomy"
        ? choice.value === (ctx.autonomy ?? "default")
        : !command.plugin && command.name === "grill" && ctx.planActive
          ? choice.value === (ctx.grill ?? "off")
          : undefined;
    result.push({
      value: choice.value,
      label: choice.label ?? choice.value,
      description: choice.description,
      current: isCurrent,
      params: choice.params,
      conflicts: choice.conflicts,
      requires: choice.requires,
      availableDuringTask: choice.availableDuringTask,
      disabledReason: fail?.reason ?? null,
    });
  }
  return result;
}

/** 构建二级交互菜单分组与扁平项列表；所有条目均仅填入输入框，由用户回车确认执行。 */
export function buildSubmenuItems(
  command: SlashCommand,
  ctx: CommandContext,
): { sections: SubmenuSection[]; flat: SubmenuAction[] } {
  const root = command.params?.[0];
  if (!root || (root.kind !== "choice" && (root.kind !== "dynamic" || root.dynamic === "model"))) {
    return { sections: [], flat: [] };
  }
  const sections: SubmenuSection[] = [];
  const primary: SubmenuAction[] = [];

  const hasBody = Boolean(ctx.hasDraftBody);
  const preserveSubmenu = isDraftPreservingSubmenuCommand(command);

  if (root.defaultBehavior) {
    const baseReason = defaultActionDisabledReason(command, root, ctx);
    const bodyReason = hasBody && !preserveSubmenu ? t("cmd.disabled_with_body") : null;
    primary.push({
      key: "__default__",
      label: t("cmd.default_action"),
      mono: false,
      description: root.defaultBehavior,
      fillText: `/${command.name}`,
      closeMenu: true,
      acceptsBody: false,
      disabledReason: baseReason ?? bodyReason,
    });
  }
  if (root.acceptsText) {
    const textFail = evaluateBranchGate({
      command,
      targetName: command.name,
      conflicts: root.textConflicts,
      requires: root.textRequires,
      availableDuringTask: root.textAvailableDuringTask,
      isTextBranch: true,
      ctx,
    });
    primary.push({
      key: "__text__",
      label: `<${textBranchParamName(command, root)}>`,
      mono: true,
      description: root.description,
      fillText: `/${command.name} `,
      closeMenu: false,
      preferHint: true,
      acceptsBody: true,
      disabledReason: textFail?.reason ?? null,
    });
  }
  if (primary.length > 0) {
    sections.push({ key: "primary", items: primary });
  }

  const choiceItems: SubmenuAction[] = [];
  const resolved = resolveParamChoices(command, root, ctx);
  for (const choice of resolved) {
    const subParam = choice.params?.[0];
    const choiceAcceptsBody = paramsAcceptBody(choice.params);
    const expectsInputNext = Boolean(
      subParam && subParam.kind !== "choice" && subParam.kind !== "dynamic",
    );
    const choiceBodyReason =
      hasBody && !choiceAcceptsBody && !preserveSubmenu ? t("cmd.disabled_with_body") : null;
    const choiceDisabled = choice.disabledReason ?? choiceBodyReason;
    choiceItems.push({
      key: `choice:${choice.value}`,
      label: choice.label,
      mono: true,
      description: choice.description,
      fillText: expectsInputNext
        ? `/${command.name} ${choice.value} `
        : `/${command.name} ${choice.value}`,
      closeMenu: !expectsInputNext,
      acceptsBody: choiceAcceptsBody,
      current: choice.current,
      statusTone: choice.statusTone,
      nextParam: subParam ? { name: subParam.name, required: subParam.required } : undefined,
      disabledReason: choiceDisabled,
    });

    // 展开 1 级固定/动态子选项（如 `cleanup all`、`reconnect <server>`），在二级菜单里一步填入。
    if (subParam && (subParam.kind === "choice" || subParam.kind === "dynamic")) {
      const nestedChoices = resolveParamChoices(command, subParam, ctx);
      for (const nested of nestedChoices) {
        choiceItems.push({
          key: `choice:${choice.value}:${nested.value}`,
          label: `${choice.value} ${nested.label}`,
          mono: true,
          description: nested.description,
          fillText: `/${command.name} ${choice.value} ${nested.value}`,
          closeMenu: true,
          acceptsBody: false,
          current: nested.current,
          statusTone: nested.statusTone,
          nested: true,
          disabledReason: choiceDisabled ?? nested.disabledReason ?? null,
        });
      }
    }
  }
  if (choiceItems.length > 0) {
    sections.push({
      key: "choices",
      heading: primary.length > 0 ? t("cmd.subcommands") : undefined,
      items: choiceItems,
    });
  }

  return { sections, flat: sections.flatMap((section) => section.items) };
}

type ChoiceMatchResult = {
  choice: ResolvedChoice;
  rank: readonly [domain: number, tier: number, secondary: number, order: number];
  matches: number[];
  descriptionMatches?: number[];
};

function matchResolvedChoiceCandidate(
  choice: ResolvedChoice,
  query: string,
  order: number,
  matchDescription = true,
): ChoiceMatchResult | null {
  if (query.length === 0) {
    return { choice, rank: [0, 0, 0, order], matches: [] };
  }
  const valueMatch = matchCommandText(choice.value, query);
  const labelMatch =
    choice.label !== choice.value ? matchCommandText(choice.label, query) : valueMatch;
  const bestName =
    valueMatch && labelMatch
      ? compareTuple(
          [valueMatch.tier, valueMatch.secondary],
          [labelMatch.tier, labelMatch.secondary],
        ) <= 0
        ? valueMatch
        : labelMatch
      : (valueMatch ?? labelMatch);
  const descMatch =
    matchDescription && choice.description ? matchDescriptionText(choice.description, query) : null;

  if (bestName) {
    return {
      choice,
      rank: [0, bestName.tier, bestName.secondary, order],
      matches: labelMatch?.indices ?? [],
      descriptionMatches: descMatch?.indices,
    };
  }
  if (descMatch) {
    return {
      choice,
      rank: [1, descMatch.tier, descMatch.secondary, order],
      matches: [],
      descriptionMatches: descMatch.indices,
    };
  }
  return null;
}

/**
 * 阶段二参数解析：当用户输入 `/命令 <args>` 且光标位于参数段时，沿结构化参数树递归或顺序钻取，
 * 产出可选参数列表（`choices`，保留置灰的不可用项并附原因）或轻量内联参数引导（`hint`）。
 */
export function resolveStage2(
  text: string,
  cursor: number,
  commands: SlashCommand[],
  features: Record<string, boolean> | undefined,
  ctx: CommandContext,
  preferHint = false,
): Stage2State | null {
  // 仅取第一个分隔空格之后的文本作为参数段起点，避免多敲空格（如 `/ask  `）把光标挡在 `prefixLen` 之前或清空 `dismissedHintKey`。
  const head = /^([ \t]*)\/([\w-]+)([ \t])([\s\S]*)$/.exec(text);
  if (!head) return null;
  const leading = head[1];
  const typedName = head[2];
  const sep = head[3];
  const prefixLen = leading.length + typedName.length + 1 + sep.length;
  if (cursor < prefixLen) return null;

  const command = commands.find(
    (item) => item.name === typedName || item.aliases?.includes(typedName),
  );
  if (!command) return null;
  if (command.flag !== undefined && features?.[command.flag] === false) return null;
  if (commandDisabledReason(command, { ...ctx, hasDraftBody: false }) !== null) return null;

  let commandPath = `/${typedName}`;
  const fullArgText = head[4];
  const argCursor = Math.min(Math.max(cursor - prefixLen, 0), fullArgText.length);
  let argText = fullArgText.slice(0, argCursor);
  const trailingAfterCursor = fullArgText.slice(argCursor);
  const hasTrailingBody = trailingAfterCursor.trim().length > 0;
  const caretAtEnd = cursor === text.length;

  // 插件命令只有旧 `usage` 串时退回轻量参数提示。
  if (!command.params?.length) {
    if (!command.usage) return null;
    const required = command.usage.startsWith("<");
    const empty = argText.trim() === "";
    return {
      kind: "hint",
      command,
      commandPath,
      legacyUsage: command.usage,
      required,
      empty,
      missingRequired: required && empty,
    };
  }

  const queue: CommandParamMeta[] = [...command.params];
  let depth = 0;

  while (queue.length > 0) {
    const currentParam = queue.shift();
    if (!currentParam) break;

    if (currentParam.kind === "text") {
      const empty = argText.trim() === "" && !hasTrailingBody;
      const textFail = evaluateBranchGate({
        command,
        targetName: command.name,
        conflicts: currentParam.textConflicts,
        requires: currentParam.textRequires,
        availableDuringTask: currentParam.textAvailableDuringTask,
        isTextBranch: true,
        ctx,
      });
      return {
        kind: "hint",
        command,
        commandPath,
        param: currentParam,
        required: currentParam.required,
        empty,
        missingRequired: currentParam.required && empty,
        ghostPlaceholder:
          argText === "" && caretAtEnd && !textFail
            ? (currentParam.placeholder ?? undefined)
            : undefined,
        disabledReason: textFail?.reason ?? null,
      };
    }

    if (
      currentParam.kind === "path" ||
      currentParam.kind === "number" ||
      currentParam.kind === "token"
    ) {
      if (queue.length > 0) {
        const split = /^(\S+)([ \t]+)([\s\S]*)$/.exec(argText);
        if (split) {
          const token = split[1];
          const matchesScalar = currentParam.kind !== "number" || isValidNumberToken(token);
          if (matchesScalar) {
            commandPath = `${commandPath} ${token}`;
            argText = split[3];
            depth += 1;
            continue;
          }
          if (!currentParam.required) {
            depth += 1;
            continue;
          }
        }
        const trimmed = argText.trim();
        if (trimmed !== "" && (currentParam.kind !== "number" || isValidNumberToken(trimmed))) {
          const nextRequired = queue.find((param) => param.required);
          if (nextRequired) {
            return {
              kind: "hint",
              command,
              commandPath: `${commandPath} ${trimmed}`,
              param: nextRequired,
              required: true,
              empty: true,
              missingRequired: true,
            };
          }
        }
      }
      const empty = argText.trim() === "";
      return {
        kind: "hint",
        command,
        commandPath,
        param: currentParam,
        required: currentParam.required,
        empty,
        missingRequired: currentParam.required && empty,
        ghostPlaceholder:
          argText === "" && caretAtEnd ? (currentParam.placeholder ?? undefined) : undefined,
      };
    }

    // `model` 动态参数由独立只读模型选择器浮层直接处理，不在阶段二叠放文本引导或平铺列表。
    if (currentParam.kind === "dynamic" && currentParam.dynamic === "model") {
      return null;
    }

    const choices = resolveParamChoices(command, currentParam, ctx);
    const choiceArg = argText.replace(/^[ \t]+/, "");
    const split = /^(\S+)([ \t]+)([\s\S]*)$/.exec(choiceArg);
    if (split) {
      const token = split[1];
      const matched = matchResolvedChoice(currentParam, choices, token);
      if (matched) {
        if (matched.disabledReason) return null;
        commandPath = `${commandPath} ${matched.value}`;
        argText = split[3];
        if (matched.params?.length) {
          queue.unshift(...matched.params);
        }
        depth += 1;
        continue;
      }
      if (currentParam.acceptsText) {
        const textFail = evaluateBranchGate({
          command,
          targetName: command.name,
          conflicts: currentParam.textConflicts,
          requires: currentParam.textRequires,
          availableDuringTask: currentParam.textAvailableDuringTask,
          isTextBranch: true,
          ctx,
        });
        return {
          kind: "hint",
          command,
          commandPath,
          param: textBranchParam(command, currentParam),
          required: false,
          empty: false,
          missingRequired: false,
          disabledReason: textFail?.reason ?? null,
        };
      }
      if (!currentParam.required && queue.length > 0) {
        depth += 1;
        continue;
      }
      return null;
    }

    // 混合命令由二级菜单点选 `<objective>` 进来时，首层直接进入文本提示，避免子命令列表挡路。
    if (preferHint && depth === 0 && currentParam.acceptsText) {
      const empty = argText.trim() === "" && !hasTrailingBody;
      const textFail = evaluateBranchGate({
        command,
        targetName: command.name,
        conflicts: currentParam.textConflicts,
        requires: currentParam.textRequires,
        availableDuringTask: currentParam.textAvailableDuringTask,
        isTextBranch: true,
        ctx,
      });
      return {
        kind: "hint",
        command,
        commandPath,
        param: textBranchParam(command, currentParam),
        required: false,
        empty,
        missingRequired: false,
        ghostPlaceholder:
          argText === "" && caretAtEnd && !textFail
            ? (currentParam.placeholder ?? undefined)
            : undefined,
        disabledReason: textFail?.reason ?? null,
      };
    }

    const query = choiceArg.toLowerCase();
    if (currentParam.dynamic === "mcp_server" && choices.length === 0) {
      return {
        kind: "hint",
        command,
        commandPath,
        param: currentParam,
        required: false,
        empty: query === "",
        missingRequired: false,
        ghostPlaceholder:
          choiceArg === "" && caretAtEnd ? (currentParam.placeholder ?? undefined) : undefined,
        emptyDynamicNotice: t("cmd.mcp_no_servers"),
      };
    }

    const scored: ChoiceMatchResult[] = [];
    // 混合命令（如 `/swarm`、`/goal`）用户输入非空参数时不做描述词子串匹配，
    // 防止中文短任务（如 `/swarm 改动`、`/goal 暂停`）误撞子命令描述并被回车劫持。
    const matchDescription = !(currentParam.acceptsText && choiceArg.trim() !== "");
    for (let order = 0; order < choices.length; order += 1) {
      const hit = matchResolvedChoiceCandidate(choices[order], choiceArg, order, matchDescription);
      if (hit) scored.push(hit);
    }
    scored.sort((a, b) => compareTuple(a.rank, b.rank));

    // 用户已键入唯一完整子命令时不再弹出阻塞选择菜单，让 Enter 可直接执行；
    // 若该子命令带有必填后续参数（如 `/goal edit`）且光标后并无正文，则给出非阻塞提示提醒补充。
    if (query !== "" && scored.length === 1 && scored[0].choice.value.toLowerCase() === query) {
      if (scored[0].choice.disabledReason) return null;
      const nextRequired =
        scored[0].choice.params?.find((param) => param.required) ??
        queue.find((param) => param.required);
      if (nextRequired && !hasTrailingBody) {
        return {
          kind: "hint",
          command,
          commandPath: `${commandPath} ${scored[0].choice.value}`,
          param: nextRequired,
          required: true,
          empty: true,
          missingRequired: true,
        };
      }
      return null;
    }

    if (scored.length === 0) {
      if (currentParam.acceptsText) {
        const textFail = evaluateBranchGate({
          command,
          targetName: command.name,
          conflicts: currentParam.textConflicts,
          requires: currentParam.textRequires,
          availableDuringTask: currentParam.textAvailableDuringTask,
          isTextBranch: true,
          ctx,
        });
        return {
          kind: "hint",
          command,
          commandPath,
          param: textBranchParam(command, currentParam),
          required: false,
          empty: false,
          missingRequired: false,
          disabledReason: textFail?.reason ?? null,
        };
      }
      return null;
    }

    const items: Stage2ChoiceItem[] = scored.map(({ choice, matches, descriptionMatches }) => {
      const subParam = choice.params?.[0] ?? queue[0];
      const choiceAcceptsBody = paramsAcceptBody(choice.params);
      const expectsInputNext = Boolean(
        subParam && subParam.kind !== "choice" && subParam.kind !== "dynamic",
      );
      const bodyReason = hasTrailingBody && !choiceAcceptsBody ? t("cmd.disabled_with_body") : null;
      return {
        key: `${commandPath}:${choice.value}`,
        value: choice.value,
        label: choice.label,
        description: choice.description,
        matches,
        descriptionMatches,
        fillText: expectsInputNext
          ? `${commandPath} ${choice.value} `
          : `${commandPath} ${choice.value}`,
        closeMenu: !expectsInputNext,
        acceptsBody: choiceAcceptsBody,
        current: choice.current,
        statusTone: choice.statusTone,
        nextParam: subParam ? { name: subParam.name, required: subParam.required } : undefined,
        disabledReason: choice.disabledReason ?? bodyReason,
      };
    });

    // 若光标后已有正文（如 `/swarm |帮我重构`），且所有枚举子项均已被置灰（如仅剩 `off`），
    // 不弹全灰的阻塞菜单，直接退回非阻塞文本态，让用户能正常继续编辑或回车发送。
    if (
      hasTrailingBody &&
      currentParam.acceptsText &&
      items.every((item) => Boolean(item.disabledReason))
    ) {
      const textFail = evaluateBranchGate({
        command,
        targetName: command.name,
        conflicts: currentParam.textConflicts,
        requires: currentParam.textRequires,
        availableDuringTask: currentParam.textAvailableDuringTask,
        isTextBranch: true,
        ctx,
      });
      return {
        kind: "hint",
        command,
        commandPath,
        param: textBranchParam(command, currentParam),
        required: false,
        empty: false,
        missingRequired: false,
        disabledReason: textFail?.reason ?? null,
      };
    }

    const textFail = currentParam.acceptsText
      ? evaluateBranchGate({
          command,
          targetName: command.name,
          conflicts: currentParam.textConflicts,
          requires: currentParam.textRequires,
          availableDuringTask: currentParam.textAvailableDuringTask,
          isTextBranch: true,
          ctx,
        })
      : null;

    const baseDefaultDisabled = !currentParam.required
      ? defaultActionDisabledReason(command, currentParam, ctx)
      : null;
    const defaultDisabledReason = !currentParam.required
      ? (baseDefaultDisabled ?? (hasTrailingBody ? t("cmd.disabled_with_body") : null))
      : null;
    // 仅必填纯枚举，或非混合可选参数已键入子命令前缀（如 `/usage p`）时自动高亮首项；
    // 可选参数留空（如 `/usage `、`/mcp reconnect `）与混合命令一律不默认选中，避免 Enter 劫持默认/自由文本。
    const autoHighlightFirst =
      !currentParam.acceptsText && (currentParam.required || query.trim() !== "");

    return {
      kind: "choices",
      command,
      param: currentParam,
      commandPath,
      replaceEnd: prefixLen + argCursor,
      items,
      acceptsText: Boolean(currentParam.acceptsText),
      autoHighlightFirst,
      defaultDisabledReason,
      ghostPlaceholder:
        choiceArg === "" && caretAtEnd && !textFail
          ? (currentParam.placeholder ?? undefined)
          : undefined,
    };
  }

  return null;
}

const GRILL_LEVELS = new Set(["off", "quick", "balanced", "deep"]);
const STRICT_NO_ARG_BUILTINS = new Set(["debuginfo", "session"]);
const GOAL_LEAF_SUBS = new Set(["pause", "resume", "clear"]);

/**
 * 统一斜杠命令解析与门控裁决器：
 * 菜单、草稿胶囊校验与 `runSlash` 执行共用同一套参数树解析、冲突/前提门控、尾参合法性、
 * 嵌套命令拦截与附件兼容性判断，彻底消除多解析器漂移与半提交副作用。
 */
export function resolveCommandInvocation(
  text: string,
  commands: SlashCommand[],
  ctx: CommandContext,
  features?: Record<string, boolean>,
  options?: { hasAttachments?: boolean },
): CommandInvocation | null {
  const trimmedInput = text.trim();
  const match = /^\/([\w-]+)(?:\s+([\s\S]*))?$/.exec(trimmedInput);
  if (!match) return null;
  const typedName = match[1];
  const rawArgs = (match[2] ?? "").trim();
  const command = commands.find(
    (item) => item.name === typedName || item.aliases?.includes(typedName),
  );
  if (!command) return null;

  const hasAttachments = Boolean(options?.hasAttachments);
  const firstTokenMatch = /^(\S+)(?:\s+([\s\S]*))?$/.exec(rawArgs);
  const rawFirst = firstTokenMatch ? firstTokenMatch[1] : "";
  const rawTail = firstTokenMatch ? (firstTokenMatch[2] ?? "").trim() : "";

  const allowExitPlan =
    (!command.plugin && command.name === "plan" && rawArgs === "" && !hasAttachments) ||
    (!command.plugin && command.name === "grill" && rawFirst.toLowerCase() === "off");

  let gateFailure = evaluateCommandTopGate(command, ctx, features, { allowExitPlan });
  let branchKind: CommandBranchKind = rawArgs === "" ? "default" : "legacy";
  const choicePath: string[] = [];
  let trailingText = rawArgs;
  let missingRequiredParam: string | null = null;
  let invalidArgsMessage: string | null = null;

  if (command.params?.length) {
    const queue: CommandParamMeta[] = [...command.params];
    let remaining = rawArgs;
    let depth = 0;

    while (queue.length > 0) {
      const param = queue.shift();
      if (!param) break;

      if (remaining === "") {
        // 附带图片/文件直接发送 `/swarm` 或 `/plan` 时，走提示文本分支而非留空默认分支。
        if (
          hasAttachments &&
          depth === 0 &&
          !command.plugin &&
          (command.name === "swarm" ||
            command.name === "plan" ||
            command.name === "ask" ||
            command.name === "grill")
        ) {
          branchKind = "text";
          trailingText = "";
          if (!gateFailure) {
            gateFailure = evaluateBranchGate({
              command,
              targetName: command.name,
              conflicts: param.textConflicts,
              requires: param.textRequires,
              availableDuringTask: param.textAvailableDuringTask,
              isTextBranch: true,
              ctx,
            });
          }
          break;
        }
        if (param.required) {
          missingRequiredParam = param.name;
        } else if (depth === 0) {
          branchKind = "default";
          trailingText = "";
          if (!gateFailure) {
            gateFailure = evaluateBranchGate({
              command,
              targetName: command.name,
              conflicts: param.defaultConflicts,
              requires: param.defaultRequires,
              availableDuringTask: param.defaultAvailableDuringTask,
              ctx,
              allowExitPlan: !command.plugin && command.name === "plan",
            });
          }
        } else {
          trailingText = "";
        }
        break;
      }

      if (param.kind === "text") {
        branchKind = "text";
        trailingText = remaining;
        if (!gateFailure) {
          gateFailure = evaluateBranchGate({
            command,
            targetName:
              choicePath.length > 0 ? `${command.name} ${choicePath.join(" ")}` : command.name,
            conflicts: param.textConflicts,
            requires: param.textRequires,
            availableDuringTask: param.textAvailableDuringTask,
            isTextBranch: true,
            ctx,
          });
        }
        break;
      }

      const split = /^(\S+)(?:\s+([\s\S]*))?$/.exec(remaining);
      const token = split ? split[1] : remaining;
      const afterToken = split ? (split[2] ?? "").trim() : "";

      if (param.kind === "choice" || param.kind === "dynamic") {
        const choices = resolveParamChoices(command, param, ctx);
        const matched = matchResolvedChoice(param, choices, token);
        if (matched) {
          choicePath.push(matched.value);
          branchKind = "choice";
          const targetName = `${command.name} ${choicePath.join(" ")}`;
          if (!gateFailure) {
            gateFailure = evaluateBranchGate({
              command,
              targetName,
              conflicts: matched.conflicts,
              requires: matched.requires,
              availableDuringTask: matched.availableDuringTask,
              grillChoice:
                !command.plugin && command.name === "grill" && depth === 0
                  ? matched.value
                  : undefined,
              ctx,
              allowExitPlan: !command.plugin && command.name === "grill" && matched.value === "off",
            });
          }
          remaining = afterToken;
          if (matched.params?.length) {
            queue.unshift(...matched.params);
            depth += 1;
            continue;
          }
          if (queue.length > 0) {
            depth += 1;
            continue;
          }
          trailingText = "";
          if (remaining !== "") {
            invalidArgsMessage = t("slash.extra_args", { name: targetName });
          }
          break;
        }
        if ((param.dynamic === "mcp_server" || param.dynamic === "model") && !param.acceptsText) {
          branchKind = "scalar";
          trailingText = token;
          if (afterToken !== "") {
            invalidArgsMessage = command.usage
              ? t("slash.usage", { usage: `/${command.name} ${command.usage}` })
              : t("cmd.invalid_args");
          }
          break;
        }
        if (param.acceptsText) {
          branchKind = "text";
          trailingText = remaining;
          if (!gateFailure) {
            gateFailure = evaluateBranchGate({
              command,
              targetName: command.name,
              conflicts: param.textConflicts,
              requires: param.textRequires,
              availableDuringTask: param.textAvailableDuringTask,
              isTextBranch: true,
              ctx,
            });
          }
          break;
        }
        invalidArgsMessage = command.usage
          ? t("slash.usage", { usage: `/${command.name} ${command.usage}` })
          : t("cmd.invalid_args");
        break;
      }

      if (param.kind === "number" && !isValidNumberToken(token)) {
        invalidArgsMessage = t("cmd.invalid_number");
        break;
      }

      if (queue.length > 0) {
        remaining = afterToken;
        depth += 1;
        continue;
      }
      branchKind = "scalar";
      trailingText = remaining;
      break;
    }
  } else {
    // 兼容仅有旧 `usage` 或单测精简 CommandMeta（无 `params`）的命令。
    if (!command.plugin && STRICT_NO_ARG_BUILTINS.has(command.name) && rawArgs !== "") {
      invalidArgsMessage = t("slash.usage", { usage: `/${command.name}` });
    } else if (
      !command.plugin &&
      command.usage?.startsWith("<") &&
      rawArgs === "" &&
      (!hasAttachments || command.name === "boost")
    ) {
      missingRequiredParam = command.usage.slice(1, -1);
    } else if (!command.plugin && (command.name === "swarm" || command.name === "turbo")) {
      if (rawFirst.toLowerCase() === "off") {
        choicePath.push("off");
        branchKind = "choice";
        trailingText = "";
        if (rawTail !== "") {
          invalidArgsMessage = t("slash.extra_args", { name: `${command.name} off` });
        }
      } else if (rawArgs !== "" || hasAttachments) {
        branchKind = "text";
        trailingText = rawArgs;
        if (command.name === "turbo" && !rawArgs) missingRequiredParam = "task";
        if (!gateFailure && (ctx.promptRunning || ctx.readOnly)) {
          gateFailure = {
            kind: "running",
            reason: ctx.readOnly ? t("sw.readonly") : t("cmd.disabled_running"),
            toast: command.name === "turbo" ? t("turbo.idle") : t("sw.idle"),
          };
        }
      }
    } else if (!command.plugin && command.name === "goal") {
      if (rawFirst === "edit") {
        choicePath.push("edit");
        if (rawTail === "") {
          missingRequiredParam = "objective";
          invalidArgsMessage = t("slash.usage", { usage: "/goal edit <objective>" });
        } else {
          branchKind = "text";
          trailingText = rawTail;
        }
      } else if (GOAL_LEAF_SUBS.has(rawFirst)) {
        choicePath.push(rawFirst);
        branchKind = "choice";
        trailingText = "";
        if (rawTail !== "") {
          invalidArgsMessage = t("slash.extra_args", { name: `goal ${rawFirst}` });
        }
      } else if (rawArgs !== "") {
        branchKind = "text";
        trailingText = rawArgs;
        if (!gateFailure && (ctx.promptRunning || ctx.readOnly)) {
          gateFailure = {
            kind: "running",
            reason: ctx.readOnly ? t("sw.readonly") : t("cmd.disabled_running"),
            toast: t("cmd.disabled_running"),
          };
        }
      }
    } else if (!command.plugin && command.name === "grill") {
      const lowered = rawFirst.toLowerCase();
      if (GRILL_LEVELS.has(lowered)) {
        choicePath.push(lowered);
        if (lowered === "off") {
          branchKind = "choice";
          trailingText = "";
          if (rawTail !== "") {
            invalidArgsMessage = t("slash.extra_args", { name: "grill off" });
          }
        } else if (rawTail !== "" || hasAttachments) {
          branchKind = "text";
          trailingText = rawTail;
          if (!gateFailure && ctx.promptRunning) {
            gateFailure = {
              kind: "running",
              reason: t("cmd.disabled_running"),
              toast: t("slash.running", { name: command.name }),
            };
          }
        } else {
          branchKind = "choice";
          trailingText = "";
          if (!gateFailure && !ctx.planActive && ctx.promptRunning) {
            gateFailure = {
              kind: "running",
              reason: t("cmd.disabled_running"),
              toast: t("slash.running", { name: command.name }),
            };
          }
        }
      } else if (rawArgs !== "" || hasAttachments) {
        branchKind = "text";
        trailingText = rawArgs;
        if (!gateFailure && ctx.promptRunning) {
          gateFailure = {
            kind: "running",
            reason: t("cmd.disabled_running"),
            toast: t("slash.running", { name: command.name }),
          };
        }
      } else if (!gateFailure && !ctx.planActive && ctx.promptRunning) {
        gateFailure = {
          kind: "running",
          reason: t("cmd.disabled_running"),
          toast: t("slash.running", { name: command.name }),
        };
      }
    }
  }

  // 检查自由文本段首 token 是否嵌套其他已注册斜杠命令。
  let nestedCommand: string | null = null;
  if (command.rejectNestedCommand && trailingText !== "") {
    nestedCommand = findNestedCommand(trailingText, commands);
  }

  // Boost 可附带文件，但附件不能代替任务正文。
  const acceptsAttachments =
    !command.plugin &&
    (command.name === "ask" ||
      command.name === "boost" ||
      (command.name === "turbo" && choicePath[0] !== "off") ||
      command.name === "plan" ||
      (command.name === "grill" && choicePath[0] !== "off") ||
      (command.name === "swarm" && choicePath[0] !== "off"));

  const promptText =
    !command.plugin &&
    (command.name === "ask" ||
      command.name === "boost" ||
      command.name === "turbo" ||
      command.name === "plan" ||
      command.name === "grill" ||
      command.name === "swarm")
      ? trailingText
      : "";

  const nestedToast = nestedCommand
    ? t("slash.nested_command", { name: command.name, nested: nestedCommand })
    : null;
  const attachmentToast =
    hasAttachments && !acceptsAttachments
      ? command.name === "swarm" && choicePath[0] === "off"
        ? t("sw.no_off_files")
        : t("slash.no_attachments", { name: command.name })
      : null;

  const missingToast = missingRequiredParam
    ? !command.plugin && command.name === "goal" && choicePath[0] === "edit"
      ? t("slash.usage", { usage: "/goal edit <objective>" })
      : command.usage
        ? t("slash.usage", { usage: `/${command.name} ${command.usage}` })
        : t("cmd.missing_required", { name: missingRequiredParam })
    : null;

  // 胶囊警示态：语法错误 / 冲突 / 前提缺失 / 嵌套命令，不含正常的「必填参数尚未输入」。
  const invalidReason =
    invalidArgsMessage ?? gateFailure?.reason ?? nestedToast ?? attachmentToast ?? null;

  // 提交拦截 toast 优先级：非法尾参 > 附件不兼容 > 门控失败 > 嵌套命令 > 缺失必填参数。
  const errorToast =
    invalidArgsMessage ??
    attachmentToast ??
    gateFailure?.toast ??
    nestedToast ??
    missingToast ??
    null;

  return {
    command,
    typedName,
    rawArgs,
    branchKind,
    choicePath,
    trailingText,
    nestedCommand,
    missingRequiredParam,
    invalidArgsMessage,
    gateFailure,
    invalidReason,
    errorToast,
    acceptsAttachments,
    promptText,
  };
}

// ---------- 命令胶囊（Command Chip）：非自然语言参数收拢与编辑 ----------

const NUMERIC_PARAM_NAMES = new Set([
  "count",
  "n",
  "num",
  "number",
  "times",
  "limit",
  "max",
  "min",
  "repeat",
  "rounds",
  "steps",
  "retries",
  "depth",
  "port",
  "index",
  "seconds",
  "sec",
  "ms",
]);

const PATH_PARAM_NAMES = new Set(["path", "file", "filepath", "dir", "directory", "folder"]);

const TEXT_PARAM_NAMES = new Set([
  "text",
  "prompt",
  "question",
  "objective",
  "instruction",
  "message",
  "msg",
  "command",
  "cmd",
  "query",
  "task",
  "body",
  "content",
  "input",
  "args",
  "rest",
  "note",
  "reason",
]);

const NUMBER_TOKEN_RE = /^[+-]?\d+(?:\.\d+)?$/;

/** 参数是否属于非自然语言结构化参数（应纳入命令胶囊，而非留在外部自由正文）。 */
export function isChipParamKind(kind: CommandParamKind): boolean {
  return kind !== "text";
}

/** 校验 `number` 类参数的字面量（纯整数或小数，不接受 NaN/Infinity）。 */
export function isValidNumberToken(value: string): boolean {
  return NUMBER_TOKEN_RE.test(value.trim());
}

/**
 * 为仅有旧 `usage` 串的插件命令推断非自然语言前导参数（如 `<count> <command>`、`[on|off]`、`[path]`）。
 * 含嵌套括号或无法稳定判定的单占位符保守返回空数组，避免误把自然语言参数收进胶囊。
 */
export function inferUsageParams(usage: string | undefined): CommandParamMeta[] {
  const trimmed = usage?.trim();
  if (!trimmed) return [];
  const rawTokens: { required: boolean; inner: string }[] = [];
  let cursor = 0;
  while (cursor < trimmed.length) {
    while (cursor < trimmed.length && /\s/.test(trimmed[cursor])) cursor += 1;
    if (cursor >= trimmed.length) break;
    const open = trimmed[cursor];
    const close = open === "<" ? ">" : open === "[" ? "]" : null;
    if (!close) return [];
    const end = trimmed.indexOf(close, cursor + 1);
    if (end < 0) return [];
    const inner = trimmed.slice(cursor + 1, end).trim();
    if (!inner || /[<>[\]]/.test(inner)) return [];
    rawTokens.push({ required: open === "<", inner });
    cursor = end + 1;
  }
  if (rawTokens.length === 0) return [];

  const params: CommandParamMeta[] = [];
  for (let i = 0; i < rawTokens.length; i += 1) {
    const { required, inner } = rawTokens[i];
    const isLast = i === rawTokens.length - 1;
    if (inner.includes("|")) {
      const choices = inner
        .split("|")
        .map((part) => part.trim())
        .filter(Boolean);
      if (choices.length < 2 || choices.some((choice) => !/^[\w.-]+$/.test(choice))) return [];
      params.push({
        name: "option",
        kind: "choice",
        required,
        description: "",
        choices: choices.map((value) => ({ value, description: "" })),
      });
      continue;
    }
    const normalized = inner.replace(/\.{3}$/, "").trim();
    const lower = normalized.toLowerCase();
    if (!normalized) return [];
    if (PATH_PARAM_NAMES.has(lower)) {
      params.push({ name: normalized, kind: "path", required, description: "" });
    } else if (NUMERIC_PARAM_NAMES.has(lower)) {
      params.push({ name: normalized, kind: "number", required, description: "" });
    } else if (!isLast) {
      params.push({ name: normalized, kind: "token", required, description: "" });
    } else if (TEXT_PARAM_NAMES.has(lower) || rawTokens.length > 1) {
      params.push({ name: normalized, kind: "text", required, description: "" });
    } else {
      return [];
    }
  }
  return params.some((param) => isChipParamKind(param.kind)) ? params : [];
}

/** 命令的有效参数定义：优先用显式结构化 `params`，插件仅有 `usage` 时轻量推断。 */
export function effectiveCommandParams(command: SlashCommand): CommandParamMeta[] {
  if (command.params?.length) return command.params;
  return inferUsageParams(command.usage);
}

function matchResolvedChoice(
  param: CommandParamMeta,
  choices: ResolvedChoice[],
  raw: string,
): ResolvedChoice | undefined {
  const normalized =
    param.dynamic === "sandbox_mode" && raw.toLowerCase() === "workspace_only"
      ? "workspace-only"
      : raw;
  return choices.find((item) => item.value.toLowerCase() === normalized.toLowerCase());
}

/** 扫描 `pos` 之后的水平空白 + 单个非空白 token（不跨换行）。 */
function scanNextToken(
  text: string,
  pos: number,
): { start: number; end: number; raw: string } | null {
  let cursor = pos;
  while (cursor < text.length && (text[cursor] === " " || text[cursor] === "\t")) cursor += 1;
  if (cursor === pos || cursor >= text.length || text[cursor] === "\n" || text[cursor] === "\r") {
    return null;
  }
  const start = cursor;
  while (cursor < text.length && !/[ \t\r\n]/.test(text[cursor])) cursor += 1;
  return { start, end: cursor, raw: text.slice(start, cursor) };
}

/** 扫描单独末尾 `path` 参数（允许路径内含空格，止于行尾并去掉尾随空白）。 */
function scanTrailingPath(
  text: string,
  pos: number,
): { start: number; end: number; raw: string } | null {
  let cursor = pos;
  while (cursor < text.length && (text[cursor] === " " || text[cursor] === "\t")) cursor += 1;
  if (cursor === pos || cursor >= text.length || text[cursor] === "\n" || text[cursor] === "\r") {
    return null;
  }
  const start = cursor;
  const lineBreak = text.indexOf("\n", start);
  let end = lineBreak >= 0 ? lineBreak : text.length;
  while (
    end > start &&
    (text[end - 1] === " " || text[end - 1] === "\t" || text[end - 1] === "\r")
  ) {
    end -= 1;
  }
  if (end <= start) return null;
  return { start, end, raw: text.slice(start, end) };
}

/** 单个非自然语言参数槽（已纳入胶囊或待编辑的空槽位）。 */
export type CommandChipArg = {
  /** 在原输入文本中的起止下标；未填写时为 null。 */
  from: number | null;
  to: number | null;
  /** 参数文本值；未填写时为空串。 */
  value: string;
  param: CommandParamMeta;
  matchedChoice?: ResolvedChoice;
};

/** 输入框开头斜杠命令的胶囊解析结果。 */
export type ParsedCommandChip = {
  command: SlashCommand;
  /** 用户输入的命令名（可能是别名，不含前导 `/`）。 */
  typedName: string;
  /** 胶囊覆盖的文本范围 `[start, end)`（含命令名与已落定的非自然语言参数，不含尾随空格与自然语言正文）。 */
  start: number;
  end: number;
  /** 仅命令名本身的结束下标（`start + 1 + typedName.length`）。 */
  nameEnd: number;
  /** 已纳入胶囊的非自然语言参数。 */
  chipArgs: CommandChipArg[];
  /** 点开胶囊编辑时呈现的全部非自然语言参数槽（含已填与当前分支下可继续填写的空槽）。 */
  editableSlots: CommandChipArg[];
  /** 胶囊之后的剩余文本（含前导空白或自然语言正文）。 */
  trailingText: string;
  /** 该命令是否存在任何非自然语言参数可供点开编辑。 */
  editable: boolean;
  /** 胶囊内按序展示的文本片段：命令名 + 已纳入的非自然语言参数值。 */
  tokens: string[];
  /** 当前草稿命令在会话状态下不可用/冲突/语法错误的原因；null 表示有效。 */
  invalidReason: string | null;
};

/**
 * 解析输入开头的斜杠命令胶囊范围与结构化参数：
 * - 非自然语言参数（`choice` / `dynamic` / `path` / `number` / `token`）收拢进胶囊；
 * - 自然语言参数（`text` 或混合命令未命中子命令时的正文）留在胶囊外；
 * - `typingAt` 命中某个参数 token 时暂不吞入该 token，避免逐字键入或退格时跳变。
 */
export function parseCommandChip(
  text: string,
  commands: SlashCommand[],
  ctx: CommandContext,
  typingAt: number | null = null,
  features?: Record<string, boolean>,
  hasAttachments = false,
): ParsedCommandChip | null {
  const head = /^([ \t]*)\/([\w-]+)(?=$|\s)/.exec(text);
  if (!head) return null;
  const typedName = head[2];
  const command = commands.find(
    (item) => item.name === typedName || item.aliases?.includes(typedName),
  );
  if (!command) return null;

  const start = head[1].length;
  const nameEnd = start + 1 + typedName.length;
  const rootParams = effectiveCommandParams(command);

  const chipArgs: CommandChipArg[] = [];
  const editableSlots: CommandChipArg[] = [];
  const queue: CommandParamMeta[] = [...rootParams];
  let pos = nameEnd;
  let stopped = false;

  while (queue.length > 0) {
    const param = queue.shift();
    if (!param) break;
    if (param.kind === "text") break;

    if (stopped) {
      editableSlots.push({ from: null, to: null, value: "", param });
      continue;
    }

    const scanned =
      param.kind === "path" && queue.length === 0
        ? scanTrailingPath(text, pos)
        : scanNextToken(text, pos);

    if (!scanned || (typingAt !== null && typingAt >= scanned.start && typingAt <= scanned.end)) {
      editableSlots.push({ from: null, to: null, value: "", param });
      stopped = true;
      continue;
    }

    const { start: tokenStart, end: tokenEnd, raw } = scanned;

    if (param.kind === "choice" || param.kind === "dynamic") {
      const choices = resolveParamChoices(command, param, ctx);
      const matched = matchResolvedChoice(param, choices, raw);
      if (matched) {
        const arg: CommandChipArg = {
          from: tokenStart,
          to: tokenEnd,
          value: raw,
          param,
          matchedChoice: matched,
        };
        chipArgs.push(arg);
        editableSlots.push(arg);
        pos = tokenEnd;
        if (matched.params?.length) {
          queue.unshift(...matched.params);
        }
        continue;
      }
      // MCP server / 模型选择器参数作为单个非空白标识收拢进命令胶囊，点击可直接打开对应选择器修改。
      if (
        param.kind === "dynamic" &&
        (param.dynamic === "mcp_server" || param.dynamic === "model") &&
        !param.acceptsText
      ) {
        const arg: CommandChipArg = { from: tokenStart, to: tokenEnd, value: raw, param };
        chipArgs.push(arg);
        editableSlots.push(arg);
        pos = tokenEnd;
        continue;
      }
      if (param.acceptsText) {
        editableSlots.push({ from: null, to: null, value: "", param });
        stopped = true;
        continue;
      }
      if (!param.required && queue.length > 0) {
        editableSlots.push({ from: null, to: null, value: "", param });
        continue;
      }
      editableSlots.push({ from: null, to: null, value: "", param });
      stopped = true;
      continue;
    }

    if (param.kind === "number") {
      if (isValidNumberToken(raw)) {
        const arg: CommandChipArg = { from: tokenStart, to: tokenEnd, value: raw, param };
        chipArgs.push(arg);
        editableSlots.push(arg);
        pos = tokenEnd;
        continue;
      }
      if (!param.required && queue.length > 0) {
        editableSlots.push({ from: null, to: null, value: "", param });
        continue;
      }
      editableSlots.push({ from: null, to: null, value: "", param });
      stopped = true;
      continue;
    }

    // `path` 或 `token`
    const arg: CommandChipArg = { from: tokenStart, to: tokenEnd, value: raw, param };
    chipArgs.push(arg);
    editableSlots.push(arg);
    pos = tokenEnd;
  }

  // 命令本身在当前上下文整体禁用时立即标红；正在逐字输入未落定子参数时不误报语法错。
  const topDisabled = commandDisabledReason(command, ctx);
  let invalidReason: string | null = topDisabled;
  if (!invalidReason) {
    const typingParam = typingAt !== null && typingAt > nameEnd;
    if (!typingParam || chipArgs.length > 0) {
      const invocation = resolveCommandInvocation(text, commands, ctx, features, {
        hasAttachments,
      });
      if (invocation) {
        invalidReason = typingParam
          ? (invocation.gateFailure?.reason ?? null)
          : invocation.invalidReason;
      }
    }
  }

  return {
    command,
    typedName,
    start,
    end: pos,
    nameEnd,
    chipArgs,
    editableSlots,
    trailingText: text.slice(pos),
    editable: editableSlots.length > 0,
    tokens: [typedName, ...chipArgs.map((arg) => arg.value)],
    invalidReason,
  };
}

/** 选中的子命令选项是否带有后续的非自然语言子参数（用于在编辑浮层中保持展开并继续填写）。 */
export function choiceHasChipSubparams(choice: ResolvedChoice | undefined): boolean {
  return Boolean(choice?.params?.some((param) => isChipParamKind(param.kind)));
}

/**
 * 将命令胶囊编辑器里的参数值写回整条输入文本：
 * - 若目标分支接受后续自然语言正文（存在后续 `text` 参数或 `acceptsText`），保留原有正文并在需要继续键入时补尾随空格；
 * - 若目标分支是不接受自由正文的叶子命令（如 `/goal pause`、`/autonomy dont_ask`），只保留命令与结构化参数。
 */
export function applyCommandChipEdit(
  parsed: ParsedCommandChip,
  text: string,
  values: readonly string[],
  ctx: CommandContext,
): { text: string; caret: number; expectsText: boolean } {
  const queue: CommandParamMeta[] = [...effectiveCommandParams(parsed.command)];
  const finalTokens: string[] = [];
  let slotIndex = 0;
  let acceptsTrailingText = false;
  let expectsText = false;

  while (queue.length > 0) {
    const param = queue.shift();
    if (!param) break;
    if (param.kind === "text") {
      acceptsTrailingText = true;
      expectsText = true;
      break;
    }
    const rawValue = (values[slotIndex] ?? "").trim();
    slotIndex += 1;

    if (rawValue === "") {
      if (param.acceptsText) acceptsTrailingText = true;
      if (!param.required && queue.length > 0) continue;
      break;
    }

    finalTokens.push(rawValue);
    if (param.kind === "choice" || param.kind === "dynamic") {
      const choices = resolveParamChoices(parsed.command, param, ctx);
      const matched = matchResolvedChoice(param, choices, rawValue);
      if (matched?.params?.length) {
        queue.unshift(...matched.params);
      }
    }
  }

  const leading = text.slice(0, parsed.start);
  const header = `${leading}/${parsed.typedName}${finalTokens.length > 0 ? ` ${finalTokens.join(" ")}` : ""}`;
  const trimmedTrailing = parsed.trailingText.replace(/^[ \t]+/, "");

  let nextText: string;
  if (acceptsTrailingText) {
    if (trimmedTrailing.length > 0) {
      nextText = parsed.trailingText.startsWith("\n")
        ? `${header}${parsed.trailingText}`
        : `${header} ${trimmedTrailing}`;
    } else if (expectsText) {
      nextText = `${header} `;
    } else {
      nextText = header;
    }
  } else {
    nextText = header;
  }

  return { text: nextText, caret: nextText.length, expectsText };
}
