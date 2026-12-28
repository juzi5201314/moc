// 轮次重组：把扁平的 block 流切成「用户提示 → 按时间排列的片段」的轮次结构。
// 片段保留原始先后：连续的思考/工具/命令合成一个活动组，中间穿插的正文、
// 计划卡与告警各自成段。正文把过程切成多个工作段，正常交付后才收进外层「工作了」。

import { firstChangedBlock } from "@/lib/block-changes";
import { type MsgKey, t } from "@/lib/i18n";
import { jobNeedsAttention } from "@/lib/job-view";
import type { Block, NoteBlock } from "@/lib/transcript-model";

type UserBlock = Extract<Block, { kind: "user" }>;
type TextBlock = Extract<Block, { kind: "text" }>;
type FooterBlock = Extract<Block, { kind: "footer" }>;
type ToolBlock = Extract<Block, { kind: "tool" }>;
type PlanBlock = Extract<Block, { kind: "plan" }>;
type StatusBlock = Extract<Block, { kind: "status" }>;

export type Segment =
  | { kind: "history-work"; id: string; block: Extract<Block, { kind: "history-work" }> }
  | { kind: "activity"; id: string; blocks: Block[] }
  | { kind: "text"; id: string; block: TextBlock }
  | { kind: "yield"; id: string; block: ToolBlock }
  | { kind: "plan"; id: string; block: PlanBlock }
  | { kind: "notice"; id: string; block: StatusBlock; inline?: boolean }
  | { kind: "compaction"; id: string; block: StatusBlock }
  | { kind: "note"; id: string; block: NoteBlock }
  | { kind: "job-notice"; id: string; blocks: Extract<Block, { kind: "job-notice" }>[] };

/** 已成功交付的 `yield` 工具块：提升到正文位置展示，不藏进 Worked 折叠；失败或进行中仍留在活动流。 */
export function isDeliveredYield(block: Block): block is ToolBlock {
  return (
    block.kind === "tool" &&
    block.name === "yield" &&
    !block.preview &&
    block.status === "completed" &&
    !block.isError
  );
}

/** 只有实时接收的思考块记录开始时间，历史回放缺少耗时也已结束。 */
export function isStreamingReasoning(
  block: Block | undefined,
): block is Extract<Block, { kind: "reasoning" }> & { startedAt: number } {
  return (
    block?.kind === "reasoning" && block.startedAt !== undefined && block.durationMs === undefined
  );
}

export type Turn = {
  /** 轮次 id：优先用用户块或独立 note 块，续接轮退回首个块的 id。 */
  id: string;
  user?: UserBlock;
  /** 独立成行的本地命令 Note（空闲态或前轮已收尾时触发）；进行中回合里触发的 Note 作为常显片段留在时间线原位。 */
  note?: NoteBlock;
  /** 思考 / 命令 / 工具 / 状态 / 计划等非正文块，按原顺序。 */
  activity: Block[];
  texts: TextBlock[];
  /** 按时间排列的渲染片段。 */
  segments: Segment[];
  footer?: FooterBlock;
};

function pushSegment(turn: Turn, block: Block): void {
  if (block.kind === "history-work") {
    turn.segments.push({ kind: "history-work", id: block.id, block });
    return;
  }
  if (block.kind === "text") {
    if (!block.text.trim()) return;
    turn.segments.push({ kind: "text", id: block.id, block });
    return;
  }
  if (block.kind === "plan") {
    turn.segments.push({ kind: "plan", id: block.id, block });
    return;
  }
  if (isDeliveredYield(block)) {
    turn.segments.push({ kind: "yield", id: block.id, block });
    return;
  }
  // 成功与停止只更新原工具；每轮异常合成一个随工作流折叠的日志入口，不展示模型通知原文。
  if (block.kind === "job-notice") {
    if (!jobNeedsAttention(block.job)) return;
    const group = turn.segments.find((segment) => segment.kind === "job-notice");
    if (group?.kind === "job-notice") group.blocks.push(block);
    else turn.segments.push({ kind: "job-notice", id: block.id, blocks: [block] });
    return;
  }
  if (block.kind === "status" && block.compaction) {
    turn.segments.push({ kind: "compaction", id: block.id, block });
    return;
  }
  // 告警与错误不藏进折叠组：用户必须一眼看到。
  if (block.kind === "status" && block.tone !== "info") {
    turn.segments.push({ kind: "notice", id: block.id, block });
    return;
  }
  const last = turn.segments.at(-1);
  if (last?.kind === "activity") last.blocks.push(block);
  else turn.segments.push({ kind: "activity", id: block.id, blocks: [block] });
}

/** 判断块是否代表同轮内产生的新进展（用于淘汰过时终态并把前序告警收入工作流原位）。 */
function isResumeWorkBlock(block: Block): boolean {
  if (block.kind === "text") return block.text.trim().length > 0;
  return (
    block.kind === "tool" ||
    block.kind === "reasoning" ||
    block.kind === "swarm-wake" ||
    block.kind === "goal-round" ||
    block.kind === "history-work" ||
    block.kind === "plan"
  );
}

function isLiveWaitNotice(block: StatusBlock): boolean {
  return Boolean(block.retryWait || block.providerWait || block.transient);
}

function groupTurnsWithStarts(blocks: Block[], begin = 0, end = blocks.length) {
  const turns: Turn[] = [];
  const starts: number[] = [];
  let current: Turn | null = null;
  let hasTrailingNotice = false;

  for (let offset = begin; offset < end; offset++) {
    const block = blocks[offset];
    if (block.kind === "user") {
      current = { id: block.id, user: block, activity: [], texts: [], segments: [] };
      turns.push(current);
      starts.push(offset);
      hasTrailingNotice = false;
      continue;
    }
    if (block.kind === "note") {
      // 进行中的模型轮次尚未收到 footer 时，不劈裂该轮，将 note 作为常显片段放在触发时刻的位置；
      // 空闲态、空会话或前一个回合已收尾（含独立 bash/note）时自成独立 Turn。
      const attachToOpenTurn =
        current !== null &&
        !current.footer &&
        current.activity[0]?.kind !== "bash" &&
        (Boolean(current.user) ||
          current.texts.length > 0 ||
          current.activity.some((item) => item.kind !== "status"));
      if (attachToOpenTurn && current) {
        current.segments.push({ kind: "note", id: block.id, block });
      } else {
        turns.push({ id: block.id, note: block, activity: [], texts: [], segments: [] });
        starts.push(offset);
        current = null;
        hasTrailingNotice = false;
      }
      continue;
    }
    if (!current || block.kind === "bash") {
      current = { id: block.id, activity: [], texts: [], segments: [] };
      turns.push(current);
      starts.push(offset);
      hasTrailingNotice = false;
    }
    if (block.kind === "footer") {
      current.footer = block;
      continue;
    }
    if (block.kind === "job-notice" && !jobNeedsAttention(block.job)) continue;
    // 同轮内继续产生新的模型输出/工具调用（如重试、蜂群唤醒或非致命告警后继续执行）：
    // 1. 若存在过时的终态尾注，一并清掉该次失败遗留的终态错误；
    // 2. 其余非等待态告警改为内联随工作流原位滚动与折叠，不再钉在底部。
    if (isResumeWorkBlock(block)) {
      if (current.footer) {
        current.footer = undefined;
        if (hasTrailingNotice) {
          const supersededIds = new Set<string>();
          for (const segment of current.segments) {
            if (segment.kind === "notice" && !segment.inline && segment.block.tone === "error") {
              supersededIds.add(segment.id);
            }
          }
          if (supersededIds.size > 0) {
            const nextSegments: Segment[] = [];
            for (const segment of current.segments) {
              if (supersededIds.has(segment.id)) continue;
              const prev = nextSegments.at(-1);
              if (segment.kind === "activity" && prev?.kind === "activity") {
                prev.blocks.push(...segment.blocks);
              } else {
                nextSegments.push(segment);
              }
            }
            current.segments = nextSegments;
            current.activity = current.activity.filter((item) => !supersededIds.has(item.id));
          }
        }
      }
      if (hasTrailingNotice) {
        for (const segment of current.segments) {
          if (
            segment.kind === "notice" &&
            !segment.inline &&
            !isLiveWaitNotice(segment.block) &&
            !segment.block.degradation
          ) {
            segment.inline = true;
          }
        }
        hasTrailingNotice = false;
      }
    }
    if (block.kind === "text") current.texts.push(block);
    else current.activity.push(block);
    pushSegment(current, block);
    if (
      block.kind === "status" &&
      !block.compaction &&
      block.tone !== "info" &&
      !isLiveWaitNotice(block)
    ) {
      hasTrailingNotice = true;
    }
  }

  return { turns, starts };
}

export function groupTurns(blocks: Block[]): Turn[] {
  return groupTurnsWithStarts(blocks).turns;
}

/**
 * 每个对话视图独立的分组缓存。输入来自不可变 store：块引用相同即内容未变。
 * 流式更新从首个改动轮次起重建；历史前插只重建新页和跨页续接轮。
 */
export type TurnGrouper = ((blocks: Block[]) => Turn[]) & {
  ids: readonly string[];
  changedIndex: number;
};

export function createTurnGrouper(): TurnGrouper {
  let previous: Block[] = [];
  let turns: Turn[] = [];
  let starts: number[] = [];
  const group: TurnGrouper = Object.assign(
    (blocks: Block[]): Turn[] => {
      if (blocks === previous) return turns;
      let changed = firstChangedBlock(previous, blocks);
      if (changed === undefined) {
        changed = 0;
        const common = Math.min(previous.length, blocks.length);
        while (changed < common && previous[changed] === blocks[changed]) changed++;
        if (changed === previous.length && changed === blocks.length) {
          previous = blocks;
          return turns;
        }
      }
      let index = changed === 0 ? 0 : Math.max(0, starts.length - 1);
      while (index > 0 && starts[index] > changed) index--;
      const begin = starts[index] ?? 0;
      const shift = blocks.length - previous.length;
      let reuse = turns.length;
      if (changed === 0 && previous.length > 0 && shift >= 0) {
        // 结果与任务通知可能跨页合并。仅复用引用相同、且从独立轮次起点开始的后缀；
        // 开头的续接、便签等是否并入前轮，必须连同新页重新判断。
        let suffix = previous.length;
        while (suffix > 0 && previous[suffix - 1] === blocks[suffix - 1 + shift]) suffix--;
        const boundary = starts.findIndex(
          (start) =>
            start >= suffix && (previous[start].kind === "user" || previous[start].kind === "bash"),
        );
        if (boundary >= 0) reuse = boundary;
      }
      const end = reuse < turns.length ? starts[reuse] + shift : blocks.length;
      const { turns: tail, starts: tailStarts } = groupTurnsWithStarts(blocks, begin, end);
      for (let i = reuse; i < turns.length; i++) {
        tail.push(turns[i]);
        tailStarts.push(starts[i] + shift);
      }
      if (
        index + tail.length !== turns.length ||
        tail.some((turn, offset) => group.ids[index + offset] !== turn.id)
      ) {
        const ids = tail.map((turn) => turn.id);
        group.ids = index === 0 ? ids : group.ids.slice(0, index).concat(ids);
      }
      if (index === 0) {
        turns = tail;
        starts = tailStarts;
      } else {
        const next = turns.slice(0, index);
        for (const turn of tail) next.push(turn);
        turns = next;
        starts.length = index;
        for (const offset of tailStarts) starts.push(offset);
      }
      group.changedIndex = index;
      previous = blocks;
      return turns;
    },
    { ids: [] as string[], changedIndex: 0 },
  );
  return group;
}

/**
 * 活动类别：执行轨迹的种类划分——行动词、行图标与组标题归纳全部以它为准。
 * `showcase` 是 moc 自有的展示类工具，归纳时并入 `tools`。
 */
export type ActivityKind =
  | "thinking"
  | "commands"
  | "code"
  | "read"
  | "readImage"
  | "write"
  | "edit"
  | "search"
  | "webSearch"
  | "webFetch"
  | "subagents"
  | "plan"
  | "questions"
  | "tools"
  | "showcase";

/** 工具名 → 活动类别。覆盖 MCP 工具前缀（`mcp__fs__read_file`）与驼峰写法。 */
function toolKind(name: string): ActivityKind {
  const normalized = name.toLowerCase();
  if (normalized === "execute") return "code";
  if (/(^|_)(web_search|websearch|search_web|google|bing|tavily|brave)(_|$)/.test(normalized)) {
    return "webSearch";
  }
  if (/(^|_)(web_fetch|webfetch|fetch|http_get|open_url|visit)(_|$)/.test(normalized)) {
    return "webFetch";
  }
  if (/(^|_)(bash|shell|terminal|exec|command|run|sh)(_|$)/.test(normalized)) return "commands";
  if (/(^|_)(subagent|task|agent|spawn|delegate|dispatch|sidekick)(_|$)/.test(normalized)) {
    return "subagents";
  }
  if (/(^|_)(read|view|capture)(_|$)/.test(normalized)) {
    return normalized.includes("image") ? "readImage" : "read";
  }
  if (/(^|_)(write|create|save)(_|$)/.test(normalized)) return "write";
  if (/(^|_)(edit|str_replace|apply_patch|patch|replace|insert|multi_edit)(_|$)/.test(normalized)) {
    return "edit";
  }
  if (/(^|_)(plan|update_plan)(_|$)/.test(normalized)) return "plan";
  if (/(^|_)(ask|question|clarify)(_|$)/.test(normalized)) return "questions";
  if (/(^|_)(search|grep|glob|find|query|rg|list)(_|$)/.test(normalized)) return "search";
  if (/(^|_)(present|render|image|screenshot|preview|artifact|display)(_|$)/.test(normalized)) {
    return "showcase";
  }
  return "tools";
}

/** 单个活动块的类别；状态更新等非动作块不计入归纳。 */
export function activityKind(block: Block): ActivityKind | null {
  switch (block.kind) {
    case "reasoning":
      return "thinking";
    case "bash":
      return "commands";
    case "plan":
      return "plan";
    case "agent-message":
    case "agent-result":
      return "subagents";
    case "tool":
      return toolKind((block as ToolBlock).name);
    default:
      return null;
  }
}

/** 分组标题的完成式文案。 */
const DONE_TITLE: Record<ActivityKind, MsgKey> = {
  thinking: "done.thinking",
  commands: "done.commands",
  code: "done.code",
  read: "done.read",
  readImage: "done.readImage",
  write: "done.write",
  edit: "done.edit",
  search: "done.search",
  webSearch: "done.webSearch",
  webFetch: "done.webFetch",
  subagents: "done.subagents",
  plan: "done.plan",
  questions: "done.questions",
  tools: "done.tools",
  showcase: "done.tools",
};

/** 分组标题的进行式文案。 */
const PRESENT_TITLE: Record<ActivityKind, MsgKey> = {
  thinking: "doing.thinking",
  commands: "doing.commands",
  code: "doing.code",
  read: "doing.read",
  readImage: "doing.readImage",
  write: "doing.write",
  edit: "doing.edit",
  search: "doing.search",
  webSearch: "doing.webSearch",
  webFetch: "doing.webFetch",
  subagents: "doing.subagents",
  plan: "doing.plan",
  questions: "doing.questions",
  tools: "doing.tools",
  showcase: "doing.tools",
};

/**
 * 归纳本轮活动，产出组标题。完成态按类别频次降序取前三拼接：
 * 两类用「A并B」、三类以上用「，」并列、相邻「已」前缀只保留一个、
 * 类别总数超过三时补「等」；进行中则只取最近动作的进行式。
 * 纯思考/无可归纳动作时退回「已完成分析」/「正在分析请求」。
 */
export function summarizeActivity(blocks: Block[], done = true): string {
  const titles = done ? DONE_TITLE : PRESENT_TITLE;
  if (!done) {
    for (let index = blocks.length - 1; index >= 0; index--) {
      const kind = activityKind(blocks[index]);
      if (kind && kind !== "thinking") return t(titles[kind === "showcase" ? "tools" : kind]);
    }
    return t(titles.thinking);
  }
  const counts = new Map<ActivityKind, number>();
  for (const block of blocks) {
    const kind = activityKind(block);
    if (!kind || kind === "thinking") continue;
    const counted = kind === "showcase" ? "tools" : kind;
    counts.set(counted, (counts.get(counted) ?? 0) + 1);
  }
  const labels = [...counts.entries()]
    .sort((a, b) => b[1] - a[1])
    .slice(0, 3)
    .map(([kind]) => t(titles[kind]));
  const first = labels[0];
  if (!first) return t(titles.thinking);
  const second = labels[1];
  if (!second) return first;
  if (labels.length === 2) {
    return t("act.pair", { a: first, b: second });
  }
  const title = labels.join(t("act.sep"));
  return counts.size > 3 ? t("act.more", { list: title }) : title;
}

/** 用时：`23s` / `12m 17s` / `1h 5m`——总秒数向下取整。 */
export function formatDuration(ms: number): string {
  const totalSeconds = Math.max(0, Math.floor(ms / 1000));
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) return t("dur.hourmin", { h: hours, m: minutes });
  return minutes > 0 ? t("dur.minsec", { m: minutes, s: seconds }) : t("dur.sec", { s: seconds });
}

/** 轮次开始的时刻：用户块优先，续接轮退回首个带时间戳的块。 */
function turnStartMs(turn: Turn): number | undefined {
  if (turn.user) return turn.user.atMs;
  for (const block of turn.activity) {
    if ("atMs" in block && block.atMs !== undefined) return block.atMs;
  }
  return undefined;
}

/**
 * 一轮的耗时。实时轮带 footer.durationMs；回放历史会话没有这一项，
 * 用 footer 与轮次开始的时刻推算。
 */
export function turnDurationMs(turn: Turn): number | undefined {
  if (turn.footer?.durationMs !== undefined) return turn.footer.durationMs;
  if (!turn.footer) return undefined;
  const startedAt = turnStartMs(turn);
  return startedAt === undefined ? undefined : Math.max(1000, turn.footer.atMs - startedAt);
}

/** 推算一组活动或正文块中最晚的结束时间戳（用于缺 footer 的中断轮补算已工作时长）。 */
function lastActivityEndMs(
  blocks: readonly Block[],
  texts: readonly TextBlock[] = [],
): number | undefined {
  let latest: number | undefined;
  const push = (ms: number | undefined) => {
    if (ms !== undefined && (latest === undefined || ms > latest)) latest = ms;
  };
  for (const block of blocks) {
    if (block.kind === "tool" || block.kind === "reasoning") {
      if (block.atMs !== undefined) push(block.atMs + (block.durationMs ?? 0));
    } else if (block.kind === "text") {
      push(block.endMs ?? block.startMs);
    } else if ("atMs" in block && block.atMs !== undefined) {
      push(block.atMs);
    }
  }
  for (const block of texts) {
    push(block.endMs ?? block.startMs);
  }
  return latest;
}

/**
 * 外层「工作了」的时长：与内层同一口径，算到最终回复的首个增量；
 * 没有最终回复或缺首字时间窗时止于 footer 时刻（与 workParts 末段一致，避免同轮重试、
 * 续跑或重连后 footer.durationMs 只计入最后一次提示而比内层段更短）；
 * 缺 footer 的中断轮退回最后一个有时间戳的活动结束时刻；全缺时退回整轮耗时。
 */
export function workDurationMs(turn: Turn, final: TextBlock | undefined): number | undefined {
  const startedAt = turnStartMs(turn);
  const endMs = final?.startMs ?? turn.footer?.atMs ?? lastActivityEndMs(turn.activity, turn.texts);
  if (endMs !== undefined && startedAt !== undefined && endMs >= startedAt) {
    return Math.max(1000, endMs - startedAt);
  }
  return turnDurationMs(turn);
}

/** 只有正常收尾的正文或交付工具能收起整轮。旧日志的正文有尾注但可能没有结束原因。 */
export function turnDelivery(turn: Turn): Segment | undefined {
  const { footer, segments } = turn;
  if (!footer || footer.empty) return;
  const finish = footer.finishReason;
  if (finish !== undefined && finish !== "Stop" && finish !== "StopSequence") return;

  let skippedCancelled = false;
  for (let index = segments.length - 1; index >= 0; index--) {
    const segment = segments[index];
    if (segment.kind === "text") return skippedCancelled ? undefined : segment;
    if (segment.kind === "compaction") return;
    if (segment.kind === "yield") return finish === "Stop" ? segment : undefined;
    if (segment.kind !== "activity") continue;
    if (finish !== "Stop") return;
    // EndTurn 后同批未执行的调用会补取消占位。只允许越过占位查找交付工具。
    const last = segment.blocks.findLast(
      (block) => block.kind !== "tool" || block.status !== "cancelled",
    );
    if (!last) {
      skippedCancelled = true;
      continue;
    }
    // swarm_wait 也会返回 Stop，但仍在等消息。swarm 提交和自主轮 update_goal 完成才算交付。
    if (
      last.kind === "tool" &&
      last.status === "completed" &&
      !last.isError &&
      (last.name === "exit_plan" || last.name === "swarm" || last.name === "update_goal")
    ) {
      return segment;
    }
    return;
  }
}

/** 常显片段含子代理交付卡、计划卡、末尾或活跃会话告警与本地命令 Note；已有后续工作推进的告警、压缩与后台任务异常随工作流折叠。 */
export function pinnedSegment(segment: Segment): boolean {
  if (segment.kind === "notice") return !segment.inline;
  return segment.kind === "yield" || segment.kind === "plan" || segment.kind === "note";
}

/** 「工作了」段：两段正文之间的全部活动与常显片段。 */
export type WorkRun = {
  kind: "work";
  id: string;
  segments: Segment[];
  /** 段内全部活动块，供标题合计改动。 */
  blocks: Block[];
  /** 段开始的时刻；进行中计时与收尾后的 durationMs 共用同一口径。 */
  startMs?: number;
  durationMs?: number;
};

export type TurnPart =
  | WorkRun
  | Extract<Segment, { kind: "text" }>
  | Extract<Segment, { kind: "note" }>;

/**
 * 以正文和本地 Note 为界把片段切成「工作了」段：Note 把进行中的工作段收尾，之后的活动另起一段，
 * 使 Note 停在触发时刻的位置。时长从上一个边界（正文末个增量或 Note 时刻，首段从轮次开始）
 * 算到下一个边界，没有后续边界时止于 footer；与整轮耗时一样不足 1 秒按 1 秒计，
 * 缺时间戳的旧会话给不出时长。
 */
export function workParts(turn: Turn): TurnPart[] {
  const parts: TurnPart[] = [];
  let from = turnStartMs(turn);
  let run: WorkRun | undefined;
  const close = (to: number | undefined) => {
    if (run && from !== undefined && to !== undefined) run.durationMs = Math.max(1000, to - from);
    run = undefined;
  };
  for (const segment of turn.segments) {
    if (segment.kind === "text") {
      close(segment.block.startMs);
      parts.push(segment);
      from = segment.block.endMs;
      continue;
    }
    if (segment.kind === "note") {
      close(segment.block.atMs);
      parts.push(segment);
      from = segment.block.atMs;
      continue;
    }
    if (!run) {
      run = { kind: "work", id: segment.id, segments: [], blocks: [], startMs: from };
      parts.push(run);
    }
    run.segments.push(segment);
    if (segment.kind === "activity" || segment.kind === "job-notice") {
      run.blocks.push(...segment.blocks);
    } else if (
      segment.kind === "compaction" ||
      segment.kind === "history-work" ||
      (segment.kind === "notice" && segment.inline)
    ) {
      run.blocks.push(segment.block);
    }
  }
  close(turn.footer?.atMs ?? (run ? lastActivityEndMs(run.blocks) : undefined));
  return parts;
}

/** 从工具参数里挑一个最能说明动作的字段；description 优先（工具侧的语义化行标题）。 */
function argumentSummary(raw: string): string {
  if (!raw) return "";
  try {
    const args = JSON.parse(raw) as Record<string, unknown>;
    for (const key of ["description", "command", "cmd", "path", "file_path", "query", "pattern"]) {
      const value = args[key];
      if (typeof value === "string" && value.trim()) return value;
    }
    const first = Object.values(args).find((value) => typeof value === "string");
    return typeof first === "string" ? first : "";
  } catch {
    // 回放历史时 arguments 可能被预算截断成非法 JSON，退回正则捞关键字段。
    const match =
      /"(?:description|command|cmd|path|file_path|query|pattern)"\s*:\s*"((?:[^"\\]|\\.)*)"/.exec(
        raw,
      );
    return match?.[1] ?? raw;
  }
}

/** 活动行的一行摘要文本：思考取正文片段，命令取命令行，工具取参数摘要。 */
export function activitySnippet(block: Block, limit = 80): string {
  const clip = (text: string): string => {
    const flat = text.replace(/\s+/g, " ").trim();
    return flat.length > limit ? `${flat.slice(0, limit)}…` : flat;
  };

  switch (block.kind) {
    case "reasoning":
      // 模型常用 `**小标题**` 与 `# 标题` 起头；摘要是纯文本，去掉这类标记免得原样露出。
      return clip(block.text.replace(/\*\*|^#+\s+/gm, ""));
    case "bash":
      return clip(block.command);
    case "tool": {
      const tool = block as ToolBlock;
      const args = argumentSummary(tool.arguments);
      if (args) return clip(args);
      return clip(tool.result?.split("\n")[0] ?? "");
    }
    case "plan":
      return block.path;
    case "agent-message":
    case "agent-result":
      return clip(block.body);
    case "swarm-wake":
      return block.head !== undefined ? `#${block.head}` : clip(block.body);
    case "status":
    case "note":
      return clip(block.text);
    default:
      return "";
  }
}

/** 返回助手轮次可用于 `session/fork` 的最后一条助手消息条目 ID。 */
export function assistantTurnForkEntryId(turn: Turn): string | undefined {
  if (turn.footer?.entryId) return turn.footer.entryId;
  for (let index = turn.texts.length - 1; index >= 0; index -= 1) {
    const id = turn.texts[index].entryId;
    if (id) return id;
  }
  for (let index = turn.activity.length - 1; index >= 0; index -= 1) {
    const block = turn.activity[index];
    if (block.kind === "tool" && block.entryId) return block.entryId;
  }
  return undefined;
}
