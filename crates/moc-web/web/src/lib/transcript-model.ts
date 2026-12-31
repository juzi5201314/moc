// 转写模型：把 transcript 条目与 session/update 折叠成可渲染的块序列。
// 全部是纯函数（配合 immer 的 draft 直接修改），不碰网络与 DOM，便于单测。

import { filterWorkspaceDiff, isSessionArtifactPath } from "@/lib/artifacts";
import { type MsgKey, t } from "@/lib/i18n";
import { jobActive, jobFailed, jobNeedsAttention, jobRunState } from "@/lib/job-view";
import type { NoteAnchor } from "@/lib/transcript-notes";
import type {
  AgentInfo,
  AgentMessageOutcome,
  AgentResultMeta,
  BoostSummary,
  ChatHistoryPreview,
  CompactionInfo,
  CompactStage,
  ContentPart,
  ContextUsageResult,
  DegradationNoticeInfo,
  FinishReason,
  GoalView,
  GrillDecision,
  GrillIntensity,
  HistoryChildGroup,
  HistoryChildPreview,
  HistoryFileStat,
  HistoryResultStat,
  HistoryTurnOutline,
  HistoryViewTarget,
  HistoryWork,
  ImageSource,
  JobInfo,
  LiveOperationSnapshot,
  LiveProviderWait,
  Message,
  OperationKind,
  OperationOutcomeSummary,
  PlanInfo,
  PlanReviewSummary,
  PluginInfo,
  PromptFailure,
  ProviderWaitKind,
  RecoverableWorkSummary,
  SessionDebugInfoResult,
  SessionInfo,
  SessionInspectResult,
  SessionLockInfo,
  SessionUpdate,
  SkillsCompactAction,
  SkillsCompactResult,
  SwarmSummary,
  SwarmWakeKind,
  TodoPhase,
  ToolDiff,
  ToolFileDiff,
  ToolPreviewCall,
  ToolPreviewContent,
  ToolPreviewResolution,
  ToolProgressRow,
  ToolStatus,
  TranscriptChildCall,
  TranscriptEntry,
  TurboSummary,
  Usage,
} from "@/protocol/types";

export { mergeLocalNotes } from "@/lib/transcript-notes";
export type ToolRunState = ToolStatus | "running" | "generating" | "queued";

/** 未发送全文的用户消息或助手内容块范围；范围是原始内容块下标。 */
export type HistoryBodyRef = { id: string; span?: readonly [number, number] };

export type ToolBlock = {
  kind: "tool";
  id: string;
  /** 发起该工具调用的助手消息条目 ID，供纯工具轮次定位分叉点。 */
  entryId?: string;
  toolCallId: string;
  /** 从生成预览到持久化工具调用保持不变的身份。 */
  sourceId?: string;
  name: string;
  arguments: string;
  status: ToolRunState;
  result?: string;
  isError: boolean;
  images: ImageSource[];
  durationMs?: number;
  diff?: TranscriptDiff;
  historyArgs?: string;
  historyResult?: string;
  historyChild?: Extract<HistoryViewTarget, { kind: "child" }>;
  historyChildren?: HistoryChildGroup;
  /** 结果正文被省略时由 core 按完整结果给出的计数；存在时不能再从 `result` 统计。 */
  resultStat?: HistoryResultStat;
  orphanResult?: boolean;
  /** 调用发出的时刻（历史取 assistant 条目时间）；活动行悬停时在左侧槽显示。 */
  atMs?: number;
  children: ToolBlock[];
  progress?: ToolProgressRow[];
  awaitingPermission: boolean;
  batchId?: string;
  job?: JobInfo;
  liveOutput?: string;
  preview?: ToolPreviewContent;
  /** 由 `execute` 脚本流式解析出的计划子调用，真实执行到达后原地升级，父调用结束时清理未命中项。 */
  planned?: boolean;
  /** 当前 `children` 中尚未升级的计划子调用数；为 0/未设时跳过计划匹配与清理扫描。 */
  plannedCount?: number;
};
export type StatusTone = "info" | "warn" | "error";

export type SkillsCompactNoteData = {
  action: SkillsCompactAction;
  phase: "preparing" | "cleaning" | "generating" | "committing" | "done" | "error";
  progress?: { completed: number; total: number; skipped: number };
  result?: SkillsCompactResult;
  error?: string;
};

export type NoteBody =
  | { kind: "debug-info"; data: SessionDebugInfoResult }
  | { kind: "session-inspect"; data: SessionInspectResult }
  | { kind: "skills-compact"; data: SkillsCompactNoteData }
  | { kind: "markdown"; text: string }
  | { kind: "plain"; text: string };

/** 本地命令便签块（不入历史、不发给模型），独立于会话告警与助手正文渲染。 */
export type NoteBlock = {
  kind: "note";
  id: string;
  /** 触发命令名（如 `/debuginfo`、`/session`、`/compact-skills`、`/plugin-cmd`）。 */
  command?: string;
  /** 可选标题；无 `command` 时作为微头主标题。 */
  title?: string;
  tone: StatusTone;
  /** 纯文本回退与一键复制正文。 */
  text: string;
  body?: NoteBody;
  atMs: number;
  /** 命令请求中或长操作执行中。 */
  loading?: boolean;
  /** 折叠状态：undefined 为尚未结算的新便签（展开），之后的用户消息落入时置 false；手动切换写入显式值。 */
  open?: boolean;
  /** 历史折叠或分页时用于恢复原位。 */
  anchor?: NoteAnchor;
};

export type CompactionStatus = {
  phase: "running" | "done";
  method?: string;
  model?: string;
  tokensBefore?: number;
  tokensAfter?: number;
  durationMs?: number;
  /** 本次是否由模型重新生成了摘要；`false` 表示只裁剪历史。旧日志没有。 */
  full?: boolean;
  /** 逐阶段 token 变化，按执行顺序首尾相接；旧日志没有。 */
  stages?: CompactStage[];
};

export type Block =
  | { kind: "history-work"; id: string; entryId: string; atMs: number; work: HistoryWork }
  | {
      kind: "user";
      history?: HistoryBodyRef;
      /** 批准后在新会话发出的只读执行指令。 */
      planExecution?: boolean;
      /** 轻量历史里被截断的正文；只省略图片时不折叠短正文。 */
      textOmitted?: boolean;
      /** 轻量历史里省略的图片数，可见时从完整条目补回。 */
      omittedImages?: number;
      id: string;
      entryId?: string;
      text: string;
      images: ImageSource[];
      /** 与已加载图片一一对应；预览页可能跳过中间的大图。 */
      imageNumbers?: number[];
      /** `@` 文件/目录引用注入的附件与按路径引用的文件。 */
      attachments?: UserAttachment[];
      atMs: number;
    }
  | {
      kind: "bash";
      history?: HistoryBodyRef;
      id: string;
      toolCallId?: string;
      command: string;
      excludeFromContext?: boolean;
      output?: string;
      status?: ToolRunState;
      isError?: boolean;
      job?: JobInfo;
      liveOutput?: string;
      durationMs?: number;
      atMs: number;
    }
  | {
      kind: "agent-message";
      history?: HistoryBodyRef;
      id: string;
      fromId?: string;
      from: string;
      delivery?: AgentMessageOutcome;
      body: string;
      atMs: number;
    }
  | {
      kind: "agent-result";
      history?: HistoryBodyRef;
      id: string;
      entryId: string;
      meta: AgentResultMeta;
      body: string;
      atMs: number;
    }
  | {
      kind: "job-notice";
      id: string;
      entryId?: string;
      job: JobInfo;
      atMs: number;
    }
  | {
      kind: "goal-round";
      id: string;
      round: number;
      body: string;
      atMs: number;
      history?: HistoryBodyRef;
    }
  | {
      kind: "swarm-wake";
      id: string;
      entryId?: string;
      swarmId: string;
      wakeKind: SwarmWakeKind;
      head?: number;
      body: string;
      atMs: number;
      history?: HistoryBodyRef;
    }
  | {
      kind: "reasoning";
      history?: HistoryBodyRef;
      id: string;
      text: string;
      /** Core 分配的内容块身份，跨流式、提交与快照重建保持一致。 */
      sourceId?: string;
      startedAt?: number;
      durationMs?: number;
      /** 思考开始的时刻（历史取 assistant 条目时间）；活动行悬停时在左侧槽显示。 */
      atMs?: number;
      /** 本次模型响应 usage 报告的思考 token 数。 */
      tokens?: number;
    }
  | {
      kind: "text";
      history?: HistoryBodyRef;
      id: string;
      entryId?: string;
      sourceId?: string;
      text: string;
      /** 首个与末个正文增量到达的时刻；划分轮内工作段用，旧会话历史没有。 */
      startMs?: number;
      endMs?: number;
    }
  | ToolBlock
  | NoteBlock
  | {
      kind: "status";
      id: string;
      entryId?: string;
      atMs?: number;
      tone: StatusTone;
      text: string;
      /** 活动行中替代默认 `Status` 的语义动词（如 `Todo`）。 */
      label?: string;
      retryable?: boolean;
      retryWait?: {
        promptId: string;
        startedAt: number;
        deadline: number;
        attempt?: number;
        maxAttempts?: number;
        reason?: string;
      };
      /** 供应商调度门禁排队状态（限流冷却、并发上限或恢复探活）；拿到许可或恢复生成后自动移除。 */
      providerWait?: {
        promptId: string;
        kind: ProviderWaitKind;
        startedAt: number;
        deadline?: number;
        provider: string;
        inFlight?: number;
        limit?: number;
      };
      /** 瞬态过程提醒（如慢请求等待中）；恢复输出、重试或结束时自动移除。 */
      transient?: { promptId: string };
      /** 上下文压缩状态标记：渲染为对话流中的居中发丝分隔条而非普通活动行。 */
      compaction?: CompactionStatus;
      /** 疑似降智/上游路由异常提醒（独立于工作流折叠，支持展开证据与静音当前波次）。 */
      degradation?: DegradationNoticeInfo;
    }
  | {
      kind: "plan";
      id: string;
      planId: string;
      title: string;
      path: string;
      version: number;
      /** 提交与新提示启动的时刻，等待审批不计入两侧工作段。 */
      atMs?: number;
      resumeMs?: number;
    }
  | {
      kind: "footer";
      id: string;
      /** 该轮次对应的最后一条助手消息条目 ID，供 `Fork from here` 定位分叉点。 */
      entryId?: string;
      model?: string;
      durationMs?: number;
      finishReason?: FinishReason;
      /** 历史回放中记录到无可见内容的空 assistant 回复，用于明确提示而非静默留白。 */
      empty?: boolean;
      /** 提示失败终态的脱敏诊断元数据（冷重启无报错正文时仍可展示原因）。 */
      failure?: PromptFailure;
      atMs: number;
    };

export type LiveTurn = {
  promptId: string;
  model: string;
  startedAt: number;
  /** 本轮已落库的最后一条助手消息条目 ID，供 `prompt_finished` 写入尾注以支持立即分叉。 */
  lastAssistantEntryId?: string;
  /** 当前一轮生成的思考块与正文块 id；首个增量到达时才创建。 */
  reasoningId?: string;
  /** 当前开放思考块最近一次追加的 block_id；同响应跨段合并时判断是否补段落空行。 */
  reasoningSourceId?: string;
  /** 本轮生成最近创建的思考块 id；不受 `tool_preview` / `closeReasoning` 清空，供末尾 `usage` 回填思考 token。 */
  lastReasoningId?: string;
  textId?: string;
  /** 尚未见到非空白字符的前导文本缓冲；只有真正落出可见字符才建正文块，避免纯空白切碎工作段。 */
  pendingText?: string;
  pendingTextSourceId?: string;
  /** 活动块的位置提示；历史前插/回退后用 id 校验并重新定位。 */
  reasoningIndex?: number;
  textIndex?: number;
  /** 当前 generation 创建的块；重试回退时只清理这一段。 */
  generationBlockIds: string[];
  generationCommitted?: boolean;
  usage?: Usage;
  /** tool_call_id → batch_id，来自 tool_batch_started。 */
  batchOf: Record<string, string>;
  /** 本次 generation 预览期共享的临时批次号，让连续同类只读工具提前归组并在正式批次接管时保持原位。 */
  previewBatchId?: string;
  /** 正在等首次握手的 MCP server；生成开始即清空。 */
  mcpConnecting?: string[];
  /** 当前活跃的自动重试进度；恢复生成或结束时清空。 */
  retryWait?: { attempt?: number; maxAttempts?: number };
  /** 正在供应商门禁排队的等待态；获批许可或恢复生成时清空。 */
  providerWait?: LiveProviderWait;
  persistentDeadline?: string;
  persistentLocal?: boolean;
};

type RewindableGeneration = {
  promptId: string;
  blockIds: string[];
  footerId: string;
};

export type TranscriptFileDiff = ToolFileDiff & { historyStat?: HistoryFileStat };
export type TranscriptDiff = Omit<ToolDiff, "files"> & { files: TranscriptFileDiff[] };
export type ToolDiffRecord = {
  toolCallId: string;
  name: string;
  atMs: number;
  diff: TranscriptDiff;
  historyDetail?: Extract<HistoryViewTarget, { kind: "child_diff" | "entry_diff" }>;
};

export type SessionView = {
  info: SessionInfo;
  /** 已移入历史窗口的本地便签，按提问条目 ID 索引。 */
  historyNotes?: Record<string, NoteBlock[]>;
  readOnly: boolean;
  holder: SessionLockInfo | null;
  blocks: Block[];
  userImageCount?: number;
  userImages?: Record<number, { source: ImageSource; messageId: string; index: number }>;
  hasMore: boolean;
  beforeEntryId?: string;
  /** 已投影提问、仍须按 beforeEntryId 补齐中间活动的轮次。 */
  partialUserId?: string;
  /** 首屏之前的完整历史，窗口内的正文不进入实时 blocks。 */
  historyWindow?: {
    beforeId: string;
    count: number;
    previousId?: string;
    outline?: readonly HistoryTurnOutline[];
  };
  /** 首屏的订阅游标与页边界，切回时据此判断已加载的旧页是否仍有效。 */
  historySnapshot?: { epoch: number; seq: number; first: string; last: string };
  loadingOlder: boolean;
  olderFailed: boolean;
  running: boolean;
  /** Core 当前正在执行的主操作 ID（用于跨连接定向 `session/cancel`）。 */
  activeOperationId: string | null;
  /** Core 主槽直到原子交接或明确释放前一直有效。 */
  mainOperationId?: string | null;
  submittingEntryId?: string | null;
  activeOperationKind: OperationKind | null;
  live: LiveTurn | null;
  /** 最近结束的 generation；只由 prompt_rewound 消费。 */
  rewindable: RewindableGeneration | null;
  /** 只在工具回退之后、首次新生成之前接续已取消的调用。 */
  replayingTools: boolean;
  todos: TodoPhase[];
  plans: PlanInfo[];
  planReviews: PlanReviewSummary[];
  agents: Record<string, AgentInfo>;
  diffs: ToolDiffRecord[];
  pluginNotice: { plugin: string; code: string; message: string } | null;
  /** 最近一次 plugin/list 结果；失败或未拉到为 null。composer 斜杠命令读它。 */
  plugins: PluginInfo[] | null;
  /** session/context 的最近一次结果；未读到为 null。 */
  context: ContextUsageResult | null;
  compactingId: string | null;
  jobs: Record<string, JobInfo>;
  /** 当前会话目标（`goal_changed` 最新快照）；无目标为 null。 */
  goal: GoalView | null;
  /** 从提交 `/plan` 到内核确认期间仅用于展示，不参与命令门控。 */
  enteringPlan?: GrillIntensity;
  /** exit_plan 已结束本轮访谈，但会话可能仍在 Plan 模式等待审阅。 */
  planSubmitted: boolean;
  /** Plan 周期内的访谈决策面包屑列表（1–2 词短签 + 完整问答）。 */
  grillDecisions: GrillDecision[];
  swarm: SwarmSummary | null;
  boost: BoostSummary | null;
  turbo: TurboSummary | null;
  boostDismissed: boolean;
  /** 是否存在尚未收回或接管的 Fusion 搭档交接。 */
  fusionPending: boolean;
  /** 附着会话时的恢复摘要；蜂群中断与调度暂停以实时名册为准。 */
  recoverable: RecoverableWorkSummary | null;
  swarmRecoveryDismissed: boolean;
  /** 最近一次主操作是否在提示启动/持久化前即被服务端拒绝（`operation_finished` 无 `prompt_id`）。 */
  preStartRejected?: boolean;
  /** 当前 `blocks` 中是否存在对应类型的瞬态/等待通知，避免流式增量全表扫描 `blocks`。 */
  hasRetryNotice: boolean;
  hasProviderWaitNotice: boolean;
  hasTransientNotice: boolean;
  /** 活动工具的块路径索引（`toolCallId -> [rootIndex, ...childIndices]`），避免热路径递归扫描历史子调用树。 */
  activeToolPaths: Record<string, number[]>;
  /** 受管工作树准备阶段的实时进度提示（`worktree_prepare_progress`）。 */
  worktreeProgress?: { phase: string; detail?: string } | null;
  seq: number;
};

export function createView(info: SessionInfo): SessionView {
  return {
    info,
    readOnly: false,
    holder: info.lock ?? null,
    blocks: [],
    hasMore: false,
    loadingOlder: false,
    olderFailed: false,
    running: false,
    activeOperationId: null,
    mainOperationId: null,
    activeOperationKind: null,
    live: null,
    rewindable: null,
    replayingTools: false,
    todos: [],
    plans: [],
    planReviews: [],
    agents: {},
    diffs: [],
    pluginNotice: null,
    plugins: null,
    context: null,
    compactingId: null,
    jobs: {},
    goal: null,
    planSubmitted: Boolean(info.pending_plans),
    grillDecisions: [],
    swarm: null,
    boost: null,
    turbo: null,
    boostDismissed: false,
    fusionPending: false,
    recoverable: null,
    swarmRecoveryDismissed: false,
    hasRetryNotice: false,
    hasProviderWaitNotice: false,
    hasTransientNotice: false,
    activeToolPaths: {},
    seq: 0,
  };
}

/** 整群重试只对根会话开放；已验收群的遗留中断须在看板选择恢复。 */
export function recoverableSwarm(view: SessionView | undefined): SwarmSummary | null {
  if (!view || view.swarmRecoveryDismissed) return null;
  const { swarm } = view;
  if (!swarm || swarm.root_id !== view.info.id) return null;
  if (swarm.phase !== "running" && swarm.phase !== "planning") return null;
  return swarm.paused || swarm.pulse?.interrupted ? swarm : null;
}

/** 快照的子代理数包含工蜂，而蜂群中断数还包含协调者。只保留不随名册变化的部分。 */
export function setRecoverableWork(view: SessionView, work: RecoverableWorkSummary | null): void {
  view.swarmRecoveryDismissed = false;
  const { swarm } = view;
  if (!work || !swarm || swarm.root_id !== view.info.id) {
    view.recoverable = work;
    return;
  }
  const interrupted = swarm.pulse?.interrupted ?? 0;
  const workers = Math.max(0, interrupted - (work.prompt_suspended ? 1 : 0));
  const agents = Math.max(0, (work.suspended_agents ?? 0) - workers);
  view.recoverable =
    work.prompt_suspended || work.active_goal || agents
      ? { ...work, suspended_agents: agents, swarm_paused: false }
      : null;
}

// ---------- 内容辅助 ----------

export function messageText(message: Message): string {
  return message.content
    .flatMap((part, index) => {
      if (!("Text" in part) || isAttachmentPart(part.Text)) return [];
      const previous = message.content[index - 1];
      // 历史摘要把图片替换成占位文本；它属于前面的图片附件，不是用户正文。
      if (
        part.Text === "[image omitted]" &&
        previous &&
        "Text" in previous &&
        isAttachmentPart(previous.Text) &&
        previous.Text.startsWith('<moc-attachment kind="image" ')
      )
        return [];
      return [part.Text];
    })
    .join("");
}

const ATTACHMENT_OPEN = "<moc-attachment";
const ATTACHMENT_CLOSE = "</moc-attachment>";

function isAttachmentPart(text: string): boolean {
  return text.startsWith(`${ATTACHMENT_OPEN} `) && text.endsWith(ATTACHMENT_CLOSE);
}

/** 用户消息附件：`@` 注入的文件/目录，或按路径引用的文件（`ref` 是正文里的 `#name`）。 */
export type UserAttachment = { path: string; kind: "file" | "dir"; ref?: string };

/** 剥 `<moc-attachment path="…" kind="…">` 外壳；图片标签块（没有路径）与非注入块返回 null。 */
export function parseAttachment(text: string): UserAttachment | null {
  if (!isAttachmentPart(text)) return null;
  const header = text.slice(0, text.indexOf(">\n"));
  const attr = (name: string) => {
    const key = ` ${name}="`;
    const start = header.indexOf(key);
    if (start < 0) return null;
    const from = start + key.length;
    const end = header.indexOf('"', from);
    return end < 0 ? null : header.slice(from, end);
  };
  const path = attr("path");
  const kind = attr("kind");
  if (!path || (kind !== "file" && kind !== "dir")) return null;
  const ref = attr("ref");
  return ref ? { path, kind, ref } : { path, kind };
}

/** 用户消息里的 `@` 注入附件与按路径引用的文件。 */
export function messageAttachments(message: Message): UserAttachment[] {
  return message.content.flatMap((part) => {
    if (!("Text" in part)) return [];
    const attachment = parseAttachment(part.Text);
    return attachment ? [attachment] : [];
  });
}

/** 相邻思考段以双换行拼接，避免 `**A**` 与 `**B**` 直接粘连破坏 Markdown。 */
function joinReasoningSegment(existing: string, incoming: string): string {
  if (!incoming) return existing;
  if (!existing) return incoming;
  const trailing = existing.endsWith("\n\n") ? 2 : existing.endsWith("\n") ? 1 : 0;
  const leading = incoming.startsWith("\n\n") ? 2 : incoming.startsWith("\n") ? 1 : 0;
  const missing = Math.max(0, 2 - (trailing + leading));
  return missing > 0 ? `${existing}${"\n".repeat(missing)}${incoming}` : existing + incoming;
}

/** 按可见正文/工具边界归并消息中的连续思考段，供 prompt_finished 权威对账。 */
function collectReasoningSegments(content: readonly ContentPart[]): string[] {
  const segments: string[] = [];
  let open = false;
  for (const part of content) {
    if ("Reasoning" in part) {
      const text = reasoningText(part);
      if (!text) continue;
      if (open && segments.length > 0) {
        segments[segments.length - 1] = joinReasoningSegment(segments[segments.length - 1], text);
      } else {
        segments.push(text);
        open = true;
      }
    } else if ("Text" in part) {
      if (part.Text.trim()) open = false;
    } else if ("ToolCall" in part) {
      open = false;
    }
  }
  return segments;
}

export function reasoningText(part: ContentPart): string {
  if (!("Reasoning" in part)) return "";
  const block = part.Reasoning;
  if ("Text" in block) return block.Text.text;
  if ("Item" in block && block.Item && typeof block.Item === "object") {
    const item = block.Item as Record<string, unknown>;
    if (typeof item._moc_display_text === "string") return item._moc_display_text;
    // 与 core `ReasoningItem::visible_text` 一致：多段摘要按段落拼接，否则 `**A**` `**B**` 会粘成 `**A****B**`。
    for (const parts of [item.summary, item.content]) {
      if (!Array.isArray(parts)) continue;
      const text = parts
        .flatMap((part) => (typeof part?.text === "string" ? [part.text] : []))
        .join("\n\n");
      if (text) return text;
    }
  }
  return "";
}

export function messageImages(message: Message): ImageSource[] {
  return message.content.flatMap((part) => ("Image" in part ? [part.Image.source] : []));
}

/** 使用紧挨图片的标签，而不是按当前页或当前气泡从头计数。 */
export function messageImageNumbers(message: Message): number[] {
  const numbers: number[] = [];
  for (const [index, part] of message.content.entries()) {
    if (!("Image" in part)) continue;
    const label = message.content[index - 1];
    const number =
      label && "Text" in label && isAttachmentPart(label.Text)
        ? /^<moc-attachment kind="image" ref="#(\d+)">/.exec(label.Text)?.[1]
        : undefined;
    numbers.push(number ? Number(number) : numbers.length + 1);
  }
  return numbers;
}

export function indexUserImages(view: SessionView, blocks: Block[]) {
  for (const block of blocks) {
    if (block.kind !== "user" || !block.imageNumbers?.length) continue;
    view.userImages ??= {};
    for (const [index, number] of block.imageNumbers.entries()) {
      view.userImages[number] = {
        source: block.images[index],
        messageId: block.entryId ?? block.id,
        index,
      };
      view.userImageCount = Math.max(view.userImageCount ?? 0, number);
    }
  }
}

function newTool(
  id: string,
  toolCallId: string,
  name: string,
  args: string,
  atMs: number | undefined,
  batchId?: string,
): ToolBlock {
  return {
    kind: "tool",
    id,
    toolCallId,
    name,
    arguments: args,
    atMs,
    status: "running",
    isError: false,
    images: [],
    children: [],
    awaitingPermission: false,
    batchId,
  };
}

/** 只在顶层块序列里从后往前找工具块，不进入历史子调用树（避免 Immer 代理风暴）。 */
function findTopLevelToolWithIndex(
  blocks: Block[],
  toolCallId: string,
): { block: ToolBlock; index: number } | undefined {
  for (let index = blocks.length - 1; index >= 0; index--) {
    const block = blocks[index];
    if (block.kind === "tool" && block.toolCallId === toolCallId) return { block, index };
  }
  return undefined;
}

/** 在指定父工具的直接子调用中从后往前查找。 */
function findChildToolWithIndex(
  parent: ToolBlock,
  toolCallId: string,
): { block: ToolBlock; index: number } | undefined {
  for (let index = parent.children.length - 1; index >= 0; index--) {
    const child = parent.children[index];
    if (child.toolCallId === toolCallId) return { block: child, index };
  }
  return undefined;
}

/** 在块序列（含子调用）里从后往前找工具块。 */
export function findTool(blocks: Block[], toolCallId: string): ToolBlock | undefined {
  for (let index = blocks.length - 1; index >= 0; index--) {
    const block = blocks[index];
    if (block.kind !== "tool") continue;
    if (block.toolCallId === toolCallId) return block;
    const child = findTool(block.children, toolCallId);
    if (child) return child;
  }
  return undefined;
}

function isOpenToolStatus(status: ToolRunState): boolean {
  return status === "running" || status === "generating" || status === "queued";
}

function canResumeTool(view: SessionView, block: ToolBlock): boolean {
  return isOpenToolStatus(block.status) || (view.replayingTools && block.status === "cancelled");
}

function toolAtPath(blocks: Block[], path: readonly number[] | undefined): ToolBlock | undefined {
  if (!path || path.length === 0) return undefined;
  const root = blocks[path[0]];
  if (root?.kind !== "tool") return undefined;
  let current: ToolBlock = root;
  for (let i = 1; i < path.length; i++) {
    const child = current.children[path[i]];
    if (!child) return undefined;
    current = child;
  }
  return current;
}

function findChildToolWithPath(
  children: ToolBlock[],
  toolCallId: string,
): { block: ToolBlock; path: number[] } | undefined {
  for (let index = children.length - 1; index >= 0; index--) {
    const child = children[index];
    if (child.toolCallId === toolCallId) return { block: child, path: [index] };
    const nested = findChildToolWithPath(child.children, toolCallId);
    if (nested) return { block: nested.block, path: [index, ...nested.path] };
  }
  return undefined;
}

function findToolWithPath(
  blocks: Block[],
  toolCallId: string,
): { block: ToolBlock; path: number[] } | undefined {
  for (let index = blocks.length - 1; index >= 0; index--) {
    const block = blocks[index];
    if (block.kind !== "tool") continue;
    if (block.toolCallId === toolCallId) return { block, path: [index] };
    const nested = findChildToolWithPath(block.children, toolCallId);
    if (nested) return { block: nested.block, path: [index, ...nested.path] };
  }
  return undefined;
}

function setActiveToolPath(view: SessionView, toolCallId: string, path: number[]): void {
  view.activeToolPaths[toolCallId] = path;
}

function deleteActiveToolPath(view: SessionView, toolCallId: string): void {
  if (toolCallId in view.activeToolPaths) {
    delete view.activeToolPaths[toolCallId];
  }
}

/** 外部改写或前插 `view.blocks` 导致块下标整体偏移后，清空活动工具路径缓存。 */
export function invalidateActiveToolIndex(view: SessionView): void {
  if (Object.keys(view.activeToolPaths).length > 0) {
    view.activeToolPaths = {};
  }
}

/** 按移除的顶层块下标（升序）原地平移活动工具根下标，避免扫描历史块。 */
function shiftActiveToolRootIndices(view: SessionView, removedIndices: readonly number[]): void {
  if (removedIndices.length === 0) return;
  const entries = Object.entries(view.activeToolPaths);
  if (entries.length === 0) return;
  for (const [id, path] of entries) {
    if (path.length === 0) {
      delete view.activeToolPaths[id];
      continue;
    }
    const rootIndex = path[0];
    let shift = 0;
    let removed = false;
    for (const r of removedIndices) {
      if (r < rootIndex) shift += 1;
      else if (r === rootIndex) {
        removed = true;
        break;
      } else {
        break;
      }
    }
    if (removed) delete view.activeToolPaths[id];
    else if (shift > 0) path[0] = rootIndex - shift;
  }
}

/** 在子调用数组因插入/裁剪发生下标偏移时，重新同步该父工具下仍处于活动态的子工具路径。 */
function indexChildTools(
  view: SessionView,
  children: readonly ToolBlock[],
  parentPath: readonly number[],
): void {
  for (let index = 0; index < children.length; index++) {
    const child = children[index];
    const path = [...parentPath, index];
    if (!child.planned && isOpenToolStatus(child.status)) {
      view.activeToolPaths[child.toolCallId] = path;
    }
    if (child.children.length > 0) {
      indexChildTools(view, child.children, path);
    }
  }
}

/** 快照水合时重算瞬态/等待通知标记与活动工具索引。 */
function rebuildViewIndexes(view: SessionView): void {
  let hasRetry = false;
  let hasProviderWait = false;
  let hasTransient = false;
  const activeToolPaths: Record<string, number[]> = {};
  const indexChildren = (children: readonly ToolBlock[], parentPath: readonly number[]) => {
    for (let index = 0; index < children.length; index++) {
      const child = children[index];
      const path = [...parentPath, index];
      if (!child.planned && isOpenToolStatus(child.status)) {
        activeToolPaths[child.toolCallId] = path;
      }
      if (child.children.length > 0) indexChildren(child.children, path);
    }
  };
  for (let index = 0; index < view.blocks.length; index++) {
    const block = view.blocks[index];
    if (block.kind === "status") {
      if (block.retryWait) hasRetry = true;
      if (block.providerWait) hasProviderWait = true;
      if (block.transient) hasTransient = true;
    } else if (block.kind === "tool") {
      if (isOpenToolStatus(block.status)) {
        activeToolPaths[block.toolCallId] = [index];
      }
      if (block.children.length > 0) {
        indexChildren(block.children, [index]);
      }
    }
  }
  view.hasRetryNotice = hasRetry;
  view.hasProviderWaitNotice = hasProviderWait;
  view.hasTransientNotice = hasTransient;
  view.activeToolPaths = activeToolPaths;
}

/** 优先通过路径索引定位活动工具，仅在缓存未命中或下标错位时回退到递归扫描。 */
function resolveActiveToolWithPath(
  view: SessionView,
  toolCallId: string,
  cacheOnMiss = true,
): { block: ToolBlock; path: number[] } | undefined {
  const path = view.activeToolPaths[toolCallId];
  if (path) {
    const candidate = toolAtPath(view.blocks, path);
    if (candidate && candidate.toolCallId === toolCallId) {
      return { block: candidate, path };
    }
    delete view.activeToolPaths[toolCallId];
  }
  const found = findToolWithPath(view.blocks, toolCallId);
  if (!found) return undefined;
  if (cacheOnMiss && isOpenToolStatus(found.block.status)) {
    view.activeToolPaths[toolCallId] = found.path;
  }
  return found;
}

function resolveActiveTool(
  view: SessionView,
  toolCallId: string,
  cacheOnMiss = true,
): ToolBlock | undefined {
  return resolveActiveToolWithPath(view, toolCallId, cacheOnMiss)?.block;
}

function resolveTopLevelTool(
  view: SessionView,
  toolCallId: string,
): { block: ToolBlock; index: number } | undefined {
  const path = view.activeToolPaths[toolCallId];
  if (path && path.length === 1) {
    const candidate = view.blocks[path[0]];
    if (candidate?.kind === "tool" && candidate.toolCallId === toolCallId) {
      return { block: candidate, index: path[0] };
    }
    delete view.activeToolPaths[toolCallId];
  }
  return findTopLevelToolWithIndex(view.blocks, toolCallId);
}

function findBash(
  view: SessionView,
  toolCallId: string,
): Extract<Block, { kind: "bash" }> | undefined {
  for (let index = view.blocks.length - 1; index >= 0; index -= 1) {
    const block = view.blocks[index];
    if (block.kind === "bash" && block.toolCallId === toolCallId) return block;
  }
  return undefined;
}

/** 进程状态回填到原调用；工具调用返回不等于后台进程结束。 */
function attachJob(block: ToolBlock | Extract<Block, { kind: "bash" }>, job: JobInfo): void {
  block.job = job;
  if (!jobActive(job)) {
    block.isError = jobFailed(job);
    block.durationMs = job.duration_ms ?? undefined;
    block.status = jobRunState(job);
  }
}

function applyJob(
  view: SessionView,
  job: JobInfo,
  notice?: { entryId: string; atMs: number },
): void {
  view.jobs[job.job_id] = job;
  const tool = findTool(view.blocks, job.tool_call_id);
  if (tool) attachJob(tool, job);
  const bash = findBash(view, job.tool_call_id);
  if (bash) attachJob(bash, job);
  const existing = view.blocks.find(
    (block) => block.kind === "job-notice" && block.job.job_id === job.job_id,
  );
  if (existing?.kind === "job-notice") {
    existing.job = job;
    if (notice) existing.entryId = notice.entryId;
  } else if (job.origin !== "foreground" && (notice || !jobActive(job) || jobNeedsAttention(job))) {
    view.blocks.push({
      kind: "job-notice",
      id: nextId(view),
      job,
      entryId: notice?.entryId,
      atMs: notice?.atMs ?? job.started_at_ms + (job.duration_ms ?? 0),
    });
  }
}

/** 全量任务快照回填（`job/list`）：更新 `view.jobs` 与已加载块状态，不把分页外历史终态任务尾插到最新轮次。 */
export function syncJobsSnapshot(
  view: SessionView,
  jobs: JobInfo[],
  outputs?: Record<string, string>,
): void {
  view.jobs = Object.fromEntries(jobs.map((job) => [job.job_id, job]));
  for (const job of jobs) {
    const tool = findTool(view.blocks, job.tool_call_id);
    if (tool) attachJob(tool, job);
    const bash = findBash(view, job.tool_call_id);
    if (bash) attachJob(bash, job);
    const existing = view.blocks.find(
      (block) => block.kind === "job-notice" && block.job.job_id === job.job_id,
    );
    if (existing?.kind === "job-notice") {
      existing.job = job;
    } else if (
      job.origin !== "foreground" &&
      jobNeedsAttention(job) &&
      (jobActive(job) || tool || bash)
    ) {
      view.blocks.push({
        kind: "job-notice",
        id: nextId(view),
        job,
        atMs: job.started_at_ms + (job.duration_ms ?? 0),
      });
    }
    const tail = outputs?.[job.job_id];
    if (tail !== undefined) {
      if (tool) tool.liveOutput = tail;
      if (bash) bash.liveOutput = tail;
    }
  }
}

/** 历史及跨页合并：首次出现的位置承载最新快照，并线性回填包含子调用的原工具。 */
export function reconcileJobBlocks(blocks: Block[], current: Iterable<JobInfo> = []): Block[] {
  const notices = new Map<string, Extract<Block, { kind: "job-notice" }>>();
  const byCall = new Map<string, JobInfo>();
  for (const block of blocks) {
    if (block.kind !== "job-notice") continue;
    const existing = notices.get(block.job.job_id);
    if (existing) {
      existing.job = block.job;
      existing.entryId = block.entryId;
    } else notices.set(block.job.job_id, block);
    byCall.set(block.job.tool_call_id, block.job);
  }
  for (const job of current) {
    byCall.set(job.tool_call_id, job);
    const notice = notices.get(job.job_id);
    if (notice) notice.job = job;
  }
  if (byCall.size === 0) return blocks;
  const visit = (block: Block) => {
    if (block.kind !== "tool" && block.kind !== "bash") return;
    const job = block.toolCallId ? byCall.get(block.toolCallId) : undefined;
    if (job) attachJob(block, job);
    if (block.kind === "tool") block.children.forEach(visit);
  };
  return blocks.filter((block) => {
    if (block.kind === "job-notice") return notices.get(block.job.job_id) === block;
    visit(block);
    return true;
  });
}

// ---------- 历史 → 块 ----------

/**
 * 从历史块（含子调用）收集改动记录，与直播时 `tool_finished` 逐条推入 `view.diffs` 的内容一致；
 * 子调用先于父调用完成，按完成先后排列。刷新或重开会话后变更分页与状态条据此复原。
 */
export function historyDiffs(
  blocks: readonly Block[],
  earlierChanges?: ChatHistoryPreview["earlier_changes"],
): ToolDiffRecord[] {
  const records: ToolDiffRecord[] = [];
  const addSummary = (stats: HistoryFileStat[], record: Omit<ToolDiffRecord, "diff">) => {
    const files = stats.filter(({ path }) => !isSessionArtifactPath(path));
    if (files.length === 0) return;
    records.push({
      ...record,
      diff: {
        truncated: false,
        files: files.map((historyStat) => ({ path: historyStat.path, hunks: [], historyStat })),
      },
    });
  };
  const visit = (tool: ToolBlock) => {
    for (const child of tool.children) visit(child);
    for (const change of tool.historyChildren?.changes ?? []) {
      addSummary(change.files, {
        toolCallId: change.id,
        name: tool.name,
        atMs: tool.atMs ?? 0,
        historyDetail: {
          kind: "child_diff",
          parent_tool_call_id: tool.toolCallId,
          id: change.id,
        },
      });
    }
    if (tool.diff) {
      const workspaceDiff = filterWorkspaceDiff(tool.diff);
      if (workspaceDiff) {
        records.push({
          toolCallId: tool.toolCallId,
          name: tool.name,
          atMs: tool.atMs ?? 0,
          diff: workspaceDiff,
          historyDetail:
            tool.historyResult && workspaceDiff.files.some((file) => "historyStat" in file)
              ? { kind: "entry_diff", id: tool.historyResult }
              : undefined,
        });
      }
    }
  };
  const addChanges = (changes: HistoryWork["changes"]) => {
    for (const change of changes ?? []) {
      const { target } = change;
      if (target.kind !== "entry_diff" && target.kind !== "child_diff") continue;
      addSummary(change.files, {
        toolCallId: change.tool_call_id,
        name: change.name,
        atMs: change.at_ms,
        historyDetail: target,
      });
    }
  };
  addChanges(earlierChanges);
  for (const block of blocks) {
    if (block.kind === "tool") visit(block);
    if (block.kind === "history-work") addChanges(block.work.changes);
  }
  return records;
}

function completedCompaction(
  id: string,
  entryId: string | undefined,
  info: CompactionInfo,
): Extract<Block, { kind: "status" }> {
  return {
    kind: "status",
    id,
    entryId,
    tone: "info",
    text: t("tm.compacted", {
      method: info.method,
      before: info.tokens_before,
      after: info.tokens_after,
    }),
    compaction: {
      phase: "done",
      method: info.method,
      model: info.model ?? undefined,
      tokensBefore: info.tokens_before,
      tokensAfter: info.tokens_after,
      durationMs: info.duration_ms ?? undefined,
      full: info.full ?? undefined,
      stages: info.stages,
    },
  };
}

function degradationStatusBlock(
  id: string,
  entryId: string | undefined,
  atMs: number,
  info: DegradationNoticeInfo,
): Extract<Block, { kind: "status" }> {
  return {
    kind: "status",
    id,
    entryId,
    atMs,
    tone: "warn",
    text: info.summary,
    degradation: info,
  };
}

/**
 * 把 transcript 条目转成块序列。`idPrefix` 让同一会话多次分页的 id 不冲突。
 * 同批旧页按时间顺序共享工具索引，后一页的结果可直接回填前一页尚未提交的调用。
 */
export function entriesToBlocks(
  entries: TranscriptEntry[],
  childCalls: TranscriptChildCall[] = [],
  idPrefix = "h",
  chat?: ChatHistoryPreview,
  tools = new Map<string, ToolBlock>(),
): Block[] {
  const blocks: Block[] = [];
  let seq = 0;
  const nextId = () => `${idPrefix}${seq++}`;
  const childGroups = new Map(
    chat?.child_groups?.map((group) => [group.parent_tool_call_id, group]),
  );
  let lastAssistantEntryId: string | undefined;

  for (const entry of entries) {
    const message = entry.message;
    const work = chat?.folded_work?.[entry.id];
    if (work) {
      blocks.push({
        kind: "history-work",
        id: nextId(),
        entryId: work.first_id,
        atMs: work.at_ms,
        work,
      });
    }
    const deferred = chat?.deferred_entries?.[entry.id];
    const changes = chat?.entry_changes?.[entry.id];
    const history = deferred?.length ? { id: entry.id } : undefined;
    if (entry.compaction) {
      blocks.push(completedCompaction(nextId(), entry.id, entry.compaction));
      continue;
    }
    if (entry.degradation) {
      if (!entry.degradation.dismissed) {
        blocks.push(degradationStatusBlock(nextId(), entry.id, entry.at_ms, entry.degradation));
      }
      continue;
    }
    if (entry.bash) {
      const status = entry.tool?.status;
      blocks.push({
        history,
        kind: "bash",
        id: nextId(),
        toolCallId: entry.tool?.tool_call_id,
        command: entry.bash.command,
        excludeFromContext: entry.bash.exclude_from_context || undefined,
        // 终端输出的着色原文在 tool.display；消息里是交给模型的清理版。
        output: entry.tool?.display ?? (messageText(message) || toolResultText(message)),
        status,
        isError:
          status !== undefined ? status !== "completed" && status !== "cancelled" : undefined,
        durationMs: entry.tool?.duration_ms ?? undefined,
        atMs: entry.at_ms,
      });
      continue;
    }
    if (entry.agent) {
      blocks.push({
        history,
        kind: "agent-message",
        id: nextId(),
        fromId: entry.agent.from_id,
        from: entry.agent.from_title,
        delivery: entry.agent.delivery,
        body: messageText(message),
        atMs: entry.at_ms,
      });
      continue;
    }
    if (entry.agent_result) {
      blocks.push({
        history,
        kind: "agent-result",
        id: nextId(),
        entryId: entry.id,
        meta: entry.agent_result,
        body: messageText(message),
        atMs: entry.at_ms,
      });
      continue;
    }
    // 只读取结构化任务快照；给模型的提醒原文不进入对话展示模型。
    if (entry.job_notice) {
      blocks.push({
        kind: "job-notice",
        id: nextId(),
        entryId: entry.id,
        job: entry.job_notice,
        atMs: entry.at_ms,
      });
      continue;
    }
    if (entry.goal_round) {
      blocks.push({
        history,
        kind: "goal-round",
        id: nextId(),
        round: entry.goal_round.round,
        body: messageText(message),
        atMs: entry.at_ms,
      });
      continue;
    }
    if (entry.swarm_wake) {
      blocks.push({
        history,
        kind: "swarm-wake",
        id: nextId(),
        entryId: entry.id,
        swarmId: entry.swarm_wake.swarm_id,
        wakeKind: entry.swarm_wake.kind,
        head: entry.swarm_wake.head ?? undefined,
        body: messageText(message),
        atMs: entry.at_ms,
      });
      continue;
    }
    // 没有模型响应可承载终态时，core 写入只供展示的空 Custom 记录。
    if (message.role === "Custom" && entry.finish_reason) {
      const errorDetail = entry.error?.trim();
      if (errorDetail) {
        blocks.push({
          kind: "status",
          id: nextId(),
          entryId: entry.id,
          tone: "error",
          text: errorDetail,
          retryable: entry.failure?.retryable ?? undefined,
        });
      }
      blocks.push({
        kind: "footer",
        id: nextId(),
        entryId: lastAssistantEntryId,
        atMs: entry.at_ms,
        finishReason: entry.finish_reason,
        failure: entry.failure ?? undefined,
      });
      continue;
    }
    // 原地执行沿用计划卡；新会话没有计划卡，保留开场的执行指令。
    if (entry.plan_execution && !entry.plan_execution_start) {
      markPlanResume(blocks, entry.at_ms);
      continue;
    }
    if (entry.reminder || message.role === "Custom") {
      continue;
    }
    switch (message.role) {
      case "User":
        lastAssistantEntryId = undefined;
        blocks.push({
          kind: "user",
          history,
          textOmitted: deferred?.some((index) => "Text" in (message.content[index] ?? {})),
          omittedImages:
            deferred?.filter((index) => "ResponsePhase" in (message.content[index] ?? {})).length ||
            undefined,
          id: nextId(),
          entryId: entry.id,
          planExecution: entry.plan_execution_start,
          text: messageText(message),
          images: messageImages(message),
          imageNumbers: messageImageNumbers(message),
          attachments: messageAttachments(message),
          atMs: entry.at_ms,
        });
        break;
      case "Assistant": {
        lastAssistantEntryId = entry.id;
        let hasToolCall = false;
        let hasText = false;
        let textIndex = 0;
        let lastReasoning: Extract<Block, { kind: "reasoning" }> | undefined;
        let reasoningStart = 0;
        for (const [partIndex, part] of message.content.entries()) {
          const sourceId = entry.response?.block_ids?.[partIndex] ?? undefined;
          if ("Reasoning" in part) {
            const text = reasoningText(part);
            if (text) {
              // 同一次响应中未被正文/工具隔开的连续思考段合并展示，保持耗时与 token 归属一致。
              if (lastReasoning && blocks.at(-1) === lastReasoning) {
                lastReasoning.text = joinReasoningSegment(lastReasoning.text, text);
              } else {
                const block: Extract<Block, { kind: "reasoning" }> = {
                  kind: "reasoning",
                  id: nextId(),
                  sourceId,
                  text,
                  atMs: entry.at_ms,
                };
                lastReasoning = block;
                reasoningStart = partIndex;
                blocks.push(block);
              }
              if (lastReasoning && (lastReasoning.history || deferred?.includes(partIndex))) {
                lastReasoning.history = { id: entry.id, span: [reasoningStart, partIndex + 1] };
              }
            }
          } else if ("Text" in part) {
            if (!part.Text) continue;
            hasText = true;
            // text_spans 与响应里每个非空 Text 部分按序一一对应，跳过纯空白前必须先推进下标。
            const span = entry.response?.text_spans?.[textIndex++];
            if (!part.Text.trim()) continue;
            blocks.push({
              history: deferred?.includes(partIndex)
                ? { id: entry.id, span: [partIndex, partIndex + 1] }
                : undefined,
              kind: "text",
              id: nextId(),
              entryId: entry.id,
              sourceId,
              text: part.Text,
              startMs: span?.start_ms,
              endMs: span?.end_ms,
            });
          } else if ("ToolCall" in part) {
            hasToolCall = true;
            const call = part.ToolCall;
            const block = newTool(
              nextId(),
              call.id,
              call.name,
              call.arguments,
              entry.at_ms,
              entry.id,
            );
            // 历史里没有结果的调用已中断，读到结果时再写入实际终态。
            block.entryId = entry.id;
            block.status = "cancelled";
            block.sourceId = sourceId;
            if (deferred?.includes(partIndex)) block.historyArgs = entry.id;
            block.historyChildren = childGroups.get(call.id);
            tools.set(call.id, block);
            blocks.push(block);
          }
        }
        if (lastReasoning && entry.response) {
          if (entry.response.reasoning_duration_ms != null) {
            lastReasoning.durationMs = entry.response.reasoning_duration_ms;
          }
          if (entry.response.reasoning_tokens != null && entry.response.reasoning_tokens > 0) {
            lastReasoning.tokens = entry.response.reasoning_tokens;
          }
        }
        const finishReason = entry.finish_reason ?? undefined;
        // 缺失 finish_reason 的日志按纯文本/空响应决定尾注；存在时同步恢复仅思考或工具阶段的异常终止。
        const empty = !hasText && !hasToolCall && !lastReasoning;
        const abnormalFinish =
          finishReason &&
          finishReason !== "Stop" &&
          finishReason !== "StopSequence" &&
          finishReason !== "ToolCalls";
        if ((!hasToolCall && hasText) || empty || abnormalFinish) {
          blocks.push({
            kind: "footer",
            id: nextId(),
            entryId: entry.id,
            model: entry.response?.model,
            atMs: entry.at_ms,
            finishReason,
            ...(empty ? { empty: true } : {}),
          });
        }
        break;
      }
      case "Tool": {
        for (const part of message.content) {
          if (!("ToolResult" in part)) continue;
          const result = part.ToolResult;
          let block = tools.get(result.tool_call_id);
          if (!block) {
            block = newTool(nextId(), result.tool_call_id, t("tm.tool_result"), "", entry.at_ms);
            block.orphanResult = true;
            blocks.push(block);
          }
          block.result =
            (entry.tool?.tool_call_id === result.tool_call_id ? entry.tool.display : undefined) ??
            result.content;
          if (history || changes) block.historyResult = entry.id;
          block.resultStat = chat?.result_stats?.[result.tool_call_id];
          block.isError = result.is_error;
          block.images = result.images ?? [];
          block.status = entry.tool?.status ?? (result.is_error ? "error" : "completed");
          block.durationMs = entry.tool?.duration_ms ?? undefined;
          block.diff = withHistoryStats(entry.tool?.diff ?? undefined, changes);
          // 计划卡只由实时 plan_submitted 生成；历史里靠 exit_plan 的固定结果文本复原，状态与标题由卡片从 view.plans 读取。
          const submitted =
            block.name === "exit_plan" && !result.is_error
              ? EXIT_PLAN_RESULT.exec(result.content)
              : null;
          if (submitted) {
            const [, planId, version, path] = submitted;
            blocks.push({
              kind: "plan",
              id: nextId(),
              planId,
              title: t("tm.plan"),
              path,
              version: Number(version),
              atMs: entry.at_ms,
            });
          }
        }
        // EndTurn 工具（Stop）或被取消/崩溃恢复的工具（Cancelled / Interrupted）保留条目级终态尾注。
        if (entry.finish_reason && entry.finish_reason !== "ToolCalls") {
          blocks.push({
            kind: "footer",
            id: nextId(),
            entryId: lastAssistantEntryId,
            atMs: entry.at_ms,
            finishReason: entry.finish_reason,
          });
        }
        break;
      }
      default:
        break;
    }
  }

  for (const child of childCalls) {
    const parent = tools.get(child.parent_tool_call_id);
    if (!parent) continue;
    const block = newTool(nextId(), child.id, child.name, child.arguments, parent.atMs);
    block.result = child.display ?? child.result;
    block.status = child.status;
    block.isError = child.status === "error";
    block.durationMs = child.duration_ms ?? undefined;
    block.diff = child.diff ?? undefined;
    parent.children.push(block);
  }
  return reconcileJobBlocks(blocks);
}

/** `crates/moc-core/src/tools/plan.rs` 中 exit_plan 的成功结果：`Plan {id} (v{n}) is ready for review at {path}.` */
const EXIT_PLAN_RESULT = /^Plan (\S+) \(v(\d+)\) is ready for review at (\S+)\.$/;

export function toolResultText(message: Message): string {
  return message.content
    .flatMap((part) => ("ToolResult" in part ? [part.ToolResult.content] : []))
    .join("");
}

export function historyBodyText(entry: TranscriptEntry, ref: HistoryBodyRef): string {
  if (!ref.span) return messageText(entry.message);
  return entry.message.content.slice(...ref.span).reduce((text, part) => {
    return "Text" in part ? text + part.Text : joinReasoningSegment(text, reasoningText(part));
  }, "");
}

function withHistoryStats(
  diff: ToolDiff | undefined,
  stats: HistoryFileStat[] | undefined,
): TranscriptDiff | undefined {
  if (!diff || !stats) return diff;
  const byPath = new Map(stats.map((stat) => [stat.path, stat]));
  return {
    ...diff,
    files: diff.files.map((file) => ({ ...file, historyStat: byPath.get(file.path) })),
  };
}
export function historyChildBlock(parent: ToolBlock, item: HistoryChildPreview): ToolBlock {
  const call = item.preview;
  const block = newTool(
    `child:${parent.toolCallId}:${call.id}`,
    call.id,
    call.name,
    call.arguments,
    parent.atMs,
  );
  block.result = call.display ?? call.result;
  block.status = call.status;
  block.isError = call.status === "error";
  block.durationMs = call.duration_ms ?? undefined;
  const stats = parent.historyChildren?.changes?.find((change) => change.id === call.id)?.files;
  block.diff = withHistoryStats(call.diff ?? undefined, stats);
  block.resultStat = item.stat ?? undefined;
  if (item.deferred)
    block.historyChild = {
      kind: "child",
      parent_tool_call_id: call.parent_tool_call_id,
      id: call.id,
    };
  return block;
}

/** 快照重建后同一个块 ID 是否指向了另一段内容；历史块 ID 按页内位置分配，会话增长或回退后会错位。 */
export function reusedBlockIds(previous: readonly Block[], next: readonly Block[]): boolean {
  const identity = (block: Block) => {
    const fields = block as Partial<Record<"entryId" | "toolCallId" | "sourceId", string>> & {
      atMs?: number;
    };
    return [block.kind, fields.entryId, fields.toolCallId, fields.sourceId, fields.atMs].join("|");
  };
  const known = new Map<string, string>();
  const collect = (blocks: readonly Block[]) => {
    for (const block of blocks) {
      known.set(block.id, identity(block));
      if (block.kind === "tool") collect(block.children);
    }
  };
  collect(previous);
  const differs = (blocks: readonly Block[]): boolean =>
    blocks.some((block) => {
      const before = known.get(block.id);
      if (before !== undefined && before !== identity(block)) return true;
      return block.kind === "tool" && differs(block.children);
    });
  return differs(next);
}

/** 只有新取回的旧页可写：跨页结果、任务终态回填到这一页，不重新代理或改写已展示的块。 */
export function joinHistoryPages(older: Block[], newer: Block[], current: JobInfo[] = []): Block[] {
  if (!older.length) return newer;
  const awaiting = new Map<string, ToolBlock>();
  const notices = new Map<string, Extract<Block, { kind: "job-notice" }>>();
  for (const block of older) {
    if (block.kind === "tool" && !block.orphanResult && block.result === undefined) {
      awaiting.set(block.toolCallId, block);
    }
    if (block.kind === "job-notice") notices.set(block.job.job_id, block);
  }
  const merged = new Set<string>();
  const laterJobs: JobInfo[] = [];
  for (const block of newer) {
    if (block.kind === "job-notice") {
      laterJobs.push(block.job);
      const earlier = notices.get(block.job.job_id);
      if (earlier) {
        earlier.entryId = block.entryId;
        merged.add(block.id);
      }
      continue;
    }
    if (block.kind !== "tool" || !block.orphanResult) continue;
    const call = awaiting.get(block.toolCallId);
    if (!call) continue;
    Object.assign(call, {
      id: block.id,
      result: block.result,
      status: block.status,
      isError: block.isError,
      images: block.images,
      diff: block.diff,
      durationMs: block.durationMs,
      historyResult: block.historyResult,
      resultStat: block.resultStat,
    });
    merged.add(block.id);
    awaiting.delete(block.toolCallId);
  }
  // 通知保留最早位置，状态按时间先后覆盖，实时快照优先于历史。
  const prefix = reconcileJobBlocks(older, laterJobs.concat(current));
  return prefix.concat(merged.size ? newer.filter((block) => !merged.has(block.id)) : newer);
}

/** 与 Core 的历史轮次判定一致。 */
export function startsHistoryTurn(entry: TranscriptEntry): boolean {
  return Boolean(entry.bash) || isUserBubble(entry);
}

function isUserBubble(entry: TranscriptEntry): boolean {
  return (
    entry.message.role === "User" &&
    !entry.bash &&
    !entry.agent &&
    !entry.agent_result &&
    !entry.job_notice &&
    !entry.goal_round &&
    !entry.swarm_wake &&
    (!entry.plan_execution || !!entry.plan_execution_start) &&
    !entry.reminder
  );
}

/**
 * 直播阶段插入的用户块与正文块没有 entry id 时，提示结束后按历史条目从后往前补上；
 * 即使已通过 `prompt_started` / `steering_applied` 拿到 entry id，也会借此补齐 `@` 附件。
 */
export function attachEntryIds(blocks: Block[], entries: TranscriptEntry[]): void {
  backfill(blocks, entries.filter(isUserBubble), "user");
  backfill(
    blocks,
    entries.filter(
      (entry) => entry.message.role === "Assistant" && messageText(entry.message).trim(),
    ),
    "text",
  );
}

/** 对照用的正文前缀：分页接口会按字节截断长消息，只比较开头足够区分相邻消息。 */
function fingerprint(text: string): string {
  return text.trim().slice(0, 160);
}

function backfill(blocks: Block[], entries: TranscriptEntry[], kind: "user" | "text"): void {
  if (entries.length === 0) return;
  const assigned = new Set<string>();
  for (const block of blocks) {
    if (block.kind === kind && block.entryId) assigned.add(block.entryId);
  }
  let cursor = entries.length - 1;
  for (let index = blocks.length - 1; index >= 0 && cursor >= 0; index--) {
    const block = blocks[index];
    if (block.kind !== kind || (block.kind !== "user" && block.kind !== "text")) continue;
    if (kind === "text" && !block.text.trim()) continue;
    if (block.entryId) {
      let found = cursor;
      while (found >= 0 && entries[found].id !== block.entryId) found--;
      if (found >= 0) {
        if (block.kind === "user") {
          const attachments = messageAttachments(entries[found].message);
          if (attachments.length > 0) block.attachments = attachments;
        }
        cursor = found - 1;
      }
      continue;
    }
    const fp = fingerprint(block.text);
    let matched = cursor;
    while (
      matched >= 0 &&
      (assigned.has(entries[matched].id) ||
        fingerprint(messageText(entries[matched].message)) !== fp)
    ) {
      matched--;
    }
    if (matched >= 0) {
      block.entryId = entries[matched].id;
      assigned.add(entries[matched].id);
      if (block.kind === "user") {
        const attachments = messageAttachments(entries[matched].message);
        if (attachments.length > 0) block.attachments = attachments;
      }
      cursor = matched - 1;
    }
  }
}

// 原地执行没有新用户气泡。将执行提示的起点记在对应卡片上，不跨过后续工作。
function markPlanResume(blocks: Block[], atMs: number): void {
  for (let index = blocks.length - 1; index >= 0; index--) {
    const block = blocks[index];
    if (block.kind === "footer" || block.kind === "note" || block.kind === "status") continue;
    if (block.kind === "plan") block.resumeMs = atMs;
    return;
  }
}

/** 把 `prompt_started` 下发的权威用户消息 ID 绑定到末尾尚未回填的本地用户块。 */
function attachPendingUserEntryId(blocks: Block[], entryId: string): void {
  for (let index = blocks.length - 1; index >= 0; index--) {
    const block = blocks[index];
    if (block.kind === "footer") return;
    if (block.kind !== "user") continue;
    if (!block.entryId) block.entryId = entryId;
    return;
  }
}

// ---------- 直播更新 ----------

function nextId(view: SessionView): string {
  view.seq += 1;
  return `l${view.seq}`;
}

function pushStatus(
  view: SessionView,
  tone: StatusTone,
  text: string,
  retryable?: boolean,
): string {
  const id = nextId(view);
  view.blocks.push({ kind: "status", id, tone, text, retryable });
  trackLiveBlock(view, id);
  return id;
}

function pushPromptStatus(
  view: SessionView,
  promptId: string,
  tone: StatusTone,
  text: string,
  retryable?: boolean,
): void {
  const id = pushStatus(view, tone, text, retryable);
  if (view.rewindable?.promptId === promptId) view.rewindable.blockIds.push(id);
}

/** 手动压缩占用整个操作，自动压缩只占用提示中的一个阶段。 */
export function isCompacting(view: SessionView | undefined): boolean {
  return view?.activeOperationKind === "compact" || view?.compactingId != null;
}

/** 操作取消或重建快照时可能没有压缩终态，只移除临时占位，不推断压缩结果。 */
function clearCompactionPlaceholder(view: SessionView): void {
  const id = view.compactingId;
  if (!id) return;
  view.compactingId = null;
  const index = view.blocks.findLastIndex((block) => block.id === id);
  if (index < 0) return;
  view.blocks.splice(index, 1);
  shiftActiveToolRootIndices(view, [index]);
}

function clearRetryNotice(view: SessionView, promptId?: string): void {
  if (!view.hasRetryNotice) return;
  const removedIndices: number[] = [];
  let remaining = false;
  const next: Block[] = [];
  for (let index = 0; index < view.blocks.length; index++) {
    const block = view.blocks[index];
    if (block.kind === "status" && block.retryWait) {
      if (promptId === undefined || block.retryWait.promptId === promptId) {
        removedIndices.push(index);
        continue;
      }
      remaining = true;
    }
    next.push(block);
  }
  view.hasRetryNotice = remaining;
  if (removedIndices.length > 0) {
    view.blocks = next;
    shiftActiveToolRootIndices(view, removedIndices);
  }
}

function clearTransientNotice(view: SessionView, promptId?: string): void {
  if (!view.hasTransientNotice) return;
  const removedIndices: number[] = [];
  let remaining = false;
  const next: Block[] = [];
  for (let index = 0; index < view.blocks.length; index++) {
    const block = view.blocks[index];
    if (block.kind === "status" && block.transient) {
      if (promptId === undefined || block.transient.promptId === promptId) {
        removedIndices.push(index);
        continue;
      }
      remaining = true;
    }
    next.push(block);
  }
  view.hasTransientNotice = remaining;
  if (removedIndices.length > 0) {
    view.blocks = next;
    shiftActiveToolRootIndices(view, removedIndices);
  }
}

function clearProviderWaitNotice(view: SessionView, promptId?: string): void {
  if (!view.hasProviderWaitNotice) return;
  const removedIndices: number[] = [];
  let remaining = false;
  const next: Block[] = [];
  for (let index = 0; index < view.blocks.length; index++) {
    const block = view.blocks[index];
    if (block.kind === "status" && block.providerWait) {
      if (promptId === undefined || block.providerWait.promptId === promptId) {
        removedIndices.push(index);
        continue;
      }
      remaining = true;
    }
    next.push(block);
  }
  view.hasProviderWaitNotice = remaining;
  if (removedIndices.length > 0) {
    view.blocks = next;
    shiftActiveToolRootIndices(view, removedIndices);
  }
}

function upsertProviderWaitNotice(
  view: SessionView,
  promptId: string,
  wait: LiveProviderWait,
  now: number,
): void {
  const startedAt = wait.at_ms ?? now;
  const providerWait = {
    promptId,
    kind: wait.kind,
    startedAt,
    deadline: wait.wait_ms != null ? startedAt + wait.wait_ms : undefined,
    provider: wait.provider,
    inFlight: wait.in_flight ?? undefined,
    limit: wait.limit ?? undefined,
  };
  const existing = view.hasProviderWaitNotice
    ? view.blocks.find(
        (block) => block.kind === "status" && block.providerWait?.promptId === promptId,
      )
    : undefined;
  if (existing?.kind === "status") {
    existing.text = wait.message;
    existing.providerWait = providerWait;
  } else {
    view.blocks.push({
      kind: "status",
      id: nextId(view),
      tone: "warn",
      text: wait.message,
      providerWait,
    });
  }
  view.hasProviderWaitNotice = true;
}

function isErrorFooter(block: Block): boolean {
  if (block.kind !== "footer") return false;
  const finish = block.finishReason;
  return Boolean(
    finish && typeof finish === "object" && "Other" in finish && finish.Other === "error",
  );
}

/** 同一回合发起重试时，清除上一回失败残留的终态错误和错误尾注，避免新旧告警叠在一起。 */
function clearTrailingTurnErrors(view: SessionView): void {
  let turnStart = 0;
  for (let index = view.blocks.length - 1; index >= 0; index--) {
    const kind = view.blocks[index].kind;
    if (kind === "user" || kind === "bash") {
      turnStart = index + 1;
      break;
    }
  }
  if (turnStart >= view.blocks.length) return;
  let changed = false;
  const tail: Block[] = [];
  for (let index = turnStart; index < view.blocks.length; index++) {
    const block = view.blocks[index];
    if ((block.kind === "status" && block.tone === "error") || isErrorFooter(block)) {
      changed = true;
      continue;
    }
    tail.push(block);
  }
  if (changed) {
    view.blocks = [...view.blocks.slice(0, turnStart), ...tail];
    invalidateActiveToolIndex(view);
  }
}

/** 当前末尾轮次最近一段工作之后是否已有终态错误通知块。 */
function hasTrailingTurnError(blocks: readonly Block[]): boolean {
  for (let index = blocks.length - 1; index >= 0; index--) {
    const block = blocks[index];
    if (
      block.kind === "user" ||
      block.kind === "bash" ||
      block.kind === "tool" ||
      block.kind === "reasoning" ||
      block.kind === "swarm-wake" ||
      block.kind === "goal-round" ||
      block.kind === "history-work" ||
      block.kind === "plan" ||
      (block.kind === "text" && block.text.trim().length > 0)
    ) {
      return false;
    }
    if (block.kind === "status" && block.tone === "error") return true;
  }
  return false;
}

/** 将补录错误通知插在末尾错误尾注之前（无错误尾注则追加至末尾），保证轮次分组与重试按钮锚定一致。 */
function insertTrailingTurnError(view: SessionView, text: string): void {
  const id = nextId(view);
  const block: Extract<Block, { kind: "status" }> = {
    kind: "status",
    id,
    tone: "error",
    text,
  };
  let insertAt = view.blocks.length;
  while (insertAt > 0 && isErrorFooter(view.blocks[insertAt - 1])) {
    insertAt -= 1;
  }
  const shifted = insertAt < view.blocks.length;
  view.blocks.splice(insertAt, 0, block);
  if (shifted) invalidateActiveToolIndex(view);
}

function liveBlock(
  view: SessionView,
  kind: "text" | "reasoning",
  sourceId?: string,
): Block | undefined {
  const live = view.live;
  if (!live) return;
  const idKey = kind === "text" ? "textId" : "reasoningId";
  const key = kind === "text" ? "textIndex" : "reasoningIndex";
  if (!sourceId && !live[idKey]) return;
  const matches = (block: Block | undefined) =>
    block?.kind === kind && (sourceId ? block.sourceId === sourceId : block.id === live[idKey]);
  let index = live[key];
  if (index === undefined || !matches(view.blocks[index])) {
    index = view.blocks.findLastIndex(matches);
    live[key] = index;
  }
  const block = view.blocks[index];
  if (block) live[idKey] = block.id;
  return block;
}

function findLiveReasoning(view: SessionView): Extract<Block, { kind: "reasoning" }> | undefined {
  const block =
    liveBlock(view, "reasoning") ??
    (view.live?.lastReasoningId
      ? view.blocks.findLast((item) => item.id === view.live?.lastReasoningId)
      : undefined);
  return block?.kind === "reasoning" ? block : undefined;
}

function closeReasoning(view: SessionView, now: number) {
  const live = view.live;
  if (!live?.reasoningId) return;
  const block = liveBlock(view, "reasoning");
  if (
    block?.kind === "reasoning" &&
    block.startedAt !== undefined &&
    block.durationMs === undefined
  ) {
    block.durationMs = now - block.startedAt;
  }
  live.reasoningId = undefined;
  live.reasoningIndex = undefined;
  live.reasoningSourceId = undefined;
}

function trackLiveBlock(view: SessionView, id: string): void {
  view.live?.generationBlockIds.push(id);
}

function ensureLive(view: SessionView, promptId: string, now: number): LiveTurn {
  if (!view.live || view.live.promptId !== promptId) {
    view.live = {
      promptId,
      model: view.info.model,
      startedAt: now,
      generationBlockIds: [],
      batchOf: {},
    };
    view.running = true;
  }
  return view.live;
}

function startExistingTool(
  tool: ToolBlock,
  update: Extract<SessionUpdate, { type: "tool_started" }>,
  live: LiveTurn | null,
): void {
  if (tool.status === "cancelled") {
    tool.result = undefined;
    tool.historyResult = undefined;
    tool.resultStat = undefined;
    tool.images = [];
    tool.isError = false;
    tool.durationMs = undefined;
    tool.progress = undefined;
  }
  tool.name = update.name;
  tool.arguments = update.arguments;
  tool.status = "running";
  tool.preview = undefined;
  tool.planned = undefined;
  tool.batchId = live?.batchOf[update.tool_call_id] ?? tool.batchId;
}

function removeRewoundBlocks(view: SessionView, replayedTools: boolean): void {
  view.replayingTools = replayedTools;
  clearRetryNotice(view);
  clearTransientNotice(view);
  const rewind = view.rewindable;
  const ids = new Set(rewind?.blockIds ?? view.live?.generationBlockIds ?? []);
  if (rewind) ids.add(rewind.footerId);
  view.live = null;
  // 重试在 operation_started 和 prompt_started 之间撤回旧回复，期间仍占用会话。
  view.running = view.activeOperationKind === "retry";
  view.rewindable = null;
  if (ids.size === 0) return;

  const removedToolCalls = new Set<string>();
  const keep = (block: Block): boolean => {
    if (block.kind === "tool" && block.children.length)
      block.children = block.children.filter(keep);
    if (!ids.has(block.id)) return true;
    if (replayedTools) {
      if (block.kind === "text" || block.kind === "reasoning") return true;
      // 同批已提交的结果不会再次推送，取消状态也可能带有待核验的副作用。
      if (block.kind === "tool" && (block.result !== undefined || block.children.length > 0)) {
        return true;
      }
    }
    if (block.kind === "tool") removedToolCalls.add(block.toolCallId);
    return false;
  };
  view.blocks = view.blocks.filter(keep);
  invalidateActiveToolIndex(view);
  if (removedToolCalls.size > 0) {
    view.diffs = view.diffs.filter((diff) => !removedToolCalls.has(diff.toolCallId));
  }
}

/** 对账已流出的正文，返回尚未落到时间线上的末段；整段定稿不跨过其间的便签或工具。 */
function reconcileGenerationText(
  blocks: Extract<Block, { kind: "text" | "reasoning" }>[],
  text: string,
  finalPart?: string,
): string {
  const last = blocks.at(-1);
  if (!last) return text;
  const prefix = blocks
    .slice(0, -1)
    .map((block) => block.text)
    .join("");
  // 只有权威消息明确多出一个独立 Text 时才追加；同一正文块的流式修正仍原地更新。
  if (finalPart?.trim() && text === prefix + last.text + finalPart) return finalPart;
  if (text.startsWith(prefix)) last.text = text.slice(prefix.length);
  else {
    for (const block of blocks) block.text = "";
    last.text = text;
  }
  return "";
}

/** 权威思考覆盖：分段数一致时逐段对账，否则保留前缀并回填末段。 */
function reconcileGenerationReasoning(view: SessionView, segments: readonly string[]): boolean {
  const ids = new Set(view.live?.generationBlockIds ?? []);
  const blocks = view.blocks.filter(
    (block): block is Extract<Block, { kind: "reasoning" }> =>
      block.kind === "reasoning" && ids.has(block.id),
  );
  if (blocks.length === 0) return false;
  if (blocks.length === segments.length) {
    for (let index = 0; index < blocks.length; index++) {
      blocks[index].text = segments[index];
    }
    return true;
  }
  const combined = segments.reduce(joinReasoningSegment, "");
  reconcileGenerationText(blocks, combined);
  return true;
}

function previewCallToContent(call: ToolPreviewCall): ToolPreviewContent {
  return {
    target: call.target ?? "",
    summary: call.summary ?? "",
    body: call.body ?? "",
    language: null,
    truncated: false,
    ...(call.diff ? { diff: call.diff } : {}),
    ...(call.todos?.length ? { todos: call.todos } : {}),
    ...(call.entries?.length ? { entries: call.entries } : {}),
  };
}

/** 提取工具匹配键（路径 / 搜索词 / 命令 / 目标等），用于将真实子调用精准匹配到对应计划行。 */
function toolMatchKey(name: string, argsRaw: string, preview?: ToolPreviewContent): string {
  let args: Record<string, unknown> = {};
  if (argsRaw) {
    try {
      const parsed: unknown = JSON.parse(argsRaw);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        args = parsed as Record<string, unknown>;
      }
    } catch {
      // 忽略无法解析的参数
    }
  }
  const str = (key: string) => (typeof args[key] === "string" ? (args[key] as string).trim() : "");
  switch (name) {
    case "read":
    case "write":
    case "edit":
      return str("path") || preview?.target?.trim() || "";
    case "grep":
      return str("pattern") || preview?.target?.trim() || "";
    case "find":
      return Array.isArray(args.glob)
        ? args.glob.filter((v): v is string => typeof v === "string").join(" ")
        : preview?.target?.trim() || "";
    case "bash":
      return (
        str("description") ||
        str("command") ||
        preview?.summary?.trim() ||
        preview?.body?.trim() ||
        ""
      );
    case "web_fetch":
      return Array.isArray(args.urls)
        ? args.urls.filter((v): v is string => typeof v === "string").join(" ")
        : preview?.target?.trim() || "";
    case "skill":
      return str("name") || preview?.target?.trim() || "";
    case "message_agent":
      return str("target") || preview?.target?.trim() || "";
    case "stop_agent":
      return str("agent_id") || preview?.target?.trim() || "";
    default:
      return preview?.target?.trim() || str("path") || str("name") || str("query") || "";
  }
}

/** 将 `execute` 预览中解析出的子调用列表同步为稳定的计划子块（同位复用 id，避免重挂闪烁）。 */
function syncPreviewChildren(
  parent: ToolBlock,
  calls: readonly ToolPreviewCall[] | undefined,
  now: number,
): boolean {
  if (!calls || calls.length === 0) {
    if (parent.plannedCount || parent.children.some((child) => child.planned)) {
      parent.children = parent.children.filter((child) => !child.planned);
      parent.plannedCount = undefined;
      return true;
    }
    return false;
  }
  const real = parent.children.filter((child) => !child.planned);
  const prevPlanned = parent.children.filter((child) => child.planned);
  const nextPlanned: ToolBlock[] = calls.map((call, index) => {
    const existing = prevPlanned[index];
    const preview = previewCallToContent(call);
    const status: ToolRunState = call.complete ? "queued" : "generating";
    if (existing) {
      existing.name = call.name;
      existing.arguments = call.arguments ?? "";
      existing.status = status;
      existing.preview = preview;
      existing.planned = true;
      return existing;
    }
    const id = `${parent.id}:planned:${index}`;
    return {
      kind: "tool",
      id,
      toolCallId: id,
      name: call.name,
      arguments: call.arguments ?? "",
      status,
      isError: false,
      images: [],
      children: [],
      awaitingPermission: false,
      atMs: now,
      preview,
      planned: true,
    };
  });
  const shifted =
    real.length > 0 && parent.children.some((child, i) => i < real.length && child.planned);
  parent.children = [...real, ...nextPlanned];
  parent.plannedCount = nextPlanned.length;
  return shifted;
}

/**
 * 真实子调用到达时，优先原地升级匹配的计划子块（保持 React key / DOM 不重建）；
 * 无法匹配时（如循环多轮或动态工具名）插在剩余计划子块之前以维持时间顺序。
 */
function adoptOrInsertChild(
  parent: ToolBlock,
  incoming: {
    toolCallId: string;
    name: string;
    arguments: string;
    now: number;
    batchId?: string;
    createId: () => string;
  },
): { block: ToolBlock; reused: boolean; index: number; shifted: boolean } {
  if (parent.plannedCount) {
    let exact = -1;
    let fallbackNoKey = -1;
    let fallbackAny = -1;
    let firstPlanned = -1;
    let incomingKey: string | undefined | null = null;
    for (let index = 0; index < parent.children.length; index++) {
      const child = parent.children[index];
      if (!child.planned) continue;
      if (firstPlanned === -1) firstPlanned = index;
      if (child.name !== incoming.name) continue;
      if (incomingKey === null) {
        incomingKey = toolMatchKey(incoming.name, incoming.arguments);
      }
      const childKey = toolMatchKey(child.name, child.arguments, child.preview);
      if (incomingKey && childKey === incomingKey) {
        exact = index;
        break;
      }
      if (fallbackNoKey === -1 && !childKey) fallbackNoKey = index;
      if (fallbackAny === -1) fallbackAny = index;
    }
    const matchedIndex = exact >= 0 ? exact : fallbackNoKey >= 0 ? fallbackNoKey : fallbackAny;
    if (matchedIndex >= 0) {
      const slot = parent.children[matchedIndex];
      slot.toolCallId = incoming.toolCallId;
      slot.name = incoming.name;
      slot.arguments = incoming.arguments;
      slot.status = "running";
      slot.preview = undefined;
      slot.planned = undefined;
      slot.batchId = incoming.batchId ?? slot.batchId;
      parent.plannedCount = parent.plannedCount > 1 ? parent.plannedCount - 1 : undefined;
      return { block: slot, reused: true, index: matchedIndex, shifted: false };
    }
    const block = newTool(
      incoming.createId(),
      incoming.toolCallId,
      incoming.name,
      incoming.arguments,
      incoming.now,
      incoming.batchId,
    );
    if (firstPlanned >= 0) {
      parent.children.splice(firstPlanned, 0, block);
      return { block, reused: false, index: firstPlanned, shifted: true };
    }
    parent.plannedCount = undefined;
    parent.children.push(block);
    return { block, reused: false, index: parent.children.length - 1, shifted: false };
  }
  const block = newTool(
    incoming.createId(),
    incoming.toolCallId,
    incoming.name,
    incoming.arguments,
    incoming.now,
    incoming.batchId,
  );
  parent.children.push(block);
  return { block, reused: false, index: parent.children.length - 1, shifted: false };
}

function pruneToolPlannedChildren(tool: ToolBlock): boolean {
  if (!tool.plannedCount) return false;
  tool.children = tool.children.filter((child) => !child.planned);
  tool.plannedCount = undefined;
  for (const child of tool.children) {
    if (child.plannedCount) pruneToolPlannedChildren(child);
  }
  return true;
}

function prunePlannedChildren(view: SessionView): void {
  for (let index = 0; index < view.blocks.length; index++) {
    const block = view.blocks[index];
    if (block.kind === "tool" && block.plannedCount && pruneToolPlannedChildren(block)) {
      if (block.children.length > 0) indexChildTools(view, block.children, [index]);
    }
  }
}

/** 只处理模型直发的临时预览；已开始执行的工具及其子调用保持原位。 */
function resolveToolPreviews(view: SessionView, calls: ToolPreviewResolution[] = []): void {
  const mapping = new Map(calls.map((call) => [call.preview_id, call.tool_call_id]));
  let removed = false;
  for (let index = 0; index < view.blocks.length; index++) {
    const block = view.blocks[index];
    if (block.kind !== "tool" || !block.preview) continue;
    const oldId = block.toolCallId;
    const id = mapping.get(oldId);
    if (!id) {
      removed = true;
      deleteActiveToolPath(view, oldId);
      continue;
    }
    if (oldId !== id) deleteActiveToolPath(view, oldId);
    block.toolCallId = id;
    block.status = "queued";
    setActiveToolPath(view, id, [index]);
    if (block.plannedCount) {
      for (const child of block.children) {
        if (child.planned) child.status = "queued";
      }
    }
  }
  if (removed) {
    view.blocks = view.blocks.filter(
      (block) => !(block.kind === "tool" && block.preview && !mapping.has(block.toolCallId)),
    );
    invalidateActiveToolIndex(view);
  }
  if (calls.length === 0) prunePlannedChildren(view);
}

/** 把一条 `session/update` 折进视图；未知类型保持不变。`now` 便于测试注入。 */
export function applyUpdate(view: SessionView, update: SessionUpdate, now = Date.now()): void {
  switch (update.type) {
    case "session_unloaded":
      clearCompactionPlaceholder(view);
      view.readOnly = true;
      view.holder = null;
      view.running = false;
      view.live = null;
      view.activeOperationId = null;
      view.activeOperationKind = null;
      break;
    case "main_slot_changed":
      view.mainOperationId = update.operation_id ?? null;
      break;
    case "operation_started":
      view.mainOperationId = update.operation_id;
      view.running = true;
      view.activeOperationId = update.operation_id;
      view.activeOperationKind = update.kind;
      view.preStartRejected = false;
      break;
    case "operation_finished": {
      const outcome = update.outcome;
      if (!view.activeOperationId || view.activeOperationId === outcome.operation_id) {
        clearCompactionPlaceholder(view);
        // 快照可能落在 prompt_finished 与 operation_finished 之间，仍为该操作恢复了 live。
        if (view.activeOperationId === outcome.operation_id) view.live = null;
        view.activeOperationId = null;
        view.activeOperationKind = null;
        view.replayingTools = false;
        if (!view.live) view.running = false;
      }
      const errorText = outcome.error?.trim();
      const tail = view.blocks.at(-1);
      const rejectedBeforeStart =
        outcome.phase === "failed" &&
        !outcome.prompt_id &&
        (outcome.kind === "prompt" || outcome.kind === "retry") &&
        !(tail && isErrorFooter(tail));
      view.preStartRejected = rejectedBeforeStart;
      if (
        outcome.phase === "failed" &&
        errorText &&
        (outcome.kind === "prompt" || outcome.kind === "retry") &&
        !rejectedBeforeStart &&
        !hasTrailingTurnError(view.blocks)
      ) {
        insertTrailingTurnError(view, errorText);
      }
      break;
    }
    case "queue_changed":
      view.submittingEntryId = update.queue.submitting_entry_id;
      break;
    case "user_message_committed": {
      if (!isUserBubble(update.entry)) break;
      const already = view.blocks.some(
        (block) => block.kind === "user" && block.entryId === update.entry.id,
      );
      if (already) break;
      const converted = entriesToBlocks([update.entry], [], `c${update.entry.id}-`);
      const userBlock = converted.find(
        (block): block is Extract<Block, { kind: "user" }> => block.kind === "user",
      );
      if (!userBlock) break;
      indexUserImages(view, [userBlock]);
      // 队列项没有本地乐观块；即使正文完全相同也必须保留两个条目。
      let bound = false;
      for (
        let index = view.blocks.length - 1;
        index >= 0 && view.submittingEntryId !== update.entry.id;
        index -= 1
      ) {
        const block = view.blocks[index];
        if (block.kind === "footer") break;
        if (block.kind !== "user") continue;
        if (!block.entryId && fingerprint(block.text) === fingerprint(userBlock.text)) {
          block.entryId = update.entry.id;
          block.images = userBlock.images;
          block.imageNumbers = userBlock.imageNumbers;
          if (userBlock.attachments && userBlock.attachments.length > 0) {
            block.attachments = userBlock.attachments;
          }
          bound = true;
        }
        break;
      }
      if (!bound) pushUserBlock(view, userBlock);
      break;
    }
    case "assistant_response_committed": {
      if (view.live) {
        view.live.generationCommitted = true;
        view.live.lastAssistantEntryId = update.entry.id;
        const already = view.blocks.some(
          (block) => block.kind === "text" && block.entryId === update.entry.id,
        );
        if (!already) {
          for (let index = view.blocks.length - 1; index >= 0; index -= 1) {
            const block = view.blocks[index];
            if (block.kind === "text" && !block.entryId) {
              block.entryId = update.entry.id;
              break;
            }
          }
        }
        // 流式发出的工具块未必携带 entryId，按响应内的 tool_call_id 补齐以支持即时分叉。
        const committedCalls = new Set<string>();
        for (const part of update.entry.message.content) {
          if ("ToolCall" in part) committedCalls.add(part.ToolCall.id);
        }
        if (committedCalls.size > 0) {
          for (let index = view.blocks.length - 1; index >= 0; index -= 1) {
            const block = view.blocks[index];
            if (block.kind === "tool" && !block.entryId && committedCalls.has(block.toolCallId)) {
              block.entryId = update.entry.id;
            }
          }
        }
        const resp = update.entry.response;
        const reasoning = resp ? findLiveReasoning(view) : undefined;
        if (reasoning && resp) {
          if (resp.reasoning_tokens != null && resp.reasoning_tokens > 0) {
            reasoning.tokens = resp.reasoning_tokens;
          }
          if (reasoning.durationMs === undefined && resp.reasoning_duration_ms != null) {
            reasoning.durationMs = resp.reasoning_duration_ms;
          }
        }
      } else {
        const already = view.blocks.some(
          (block) =>
            (block.kind === "text" || block.kind === "user") && block.entryId === update.entry.id,
        );
        if (!already) {
          const converted = entriesToBlocks([update.entry], [], `c${update.entry.id}-`);
          view.blocks.push(...converted);
        }
      }
      break;
    }
    case "prompt_started":
      view.enteringPlan = undefined;
      view.planSubmitted = false;
      clearRetryNotice(view);
      clearTransientNotice(view);
      clearTrailingTurnErrors(view);
      if (update.user_entry_id) attachPendingUserEntryId(view.blocks, update.user_entry_id);
      else markPlanResume(view.blocks, now);
      view.live = {
        promptId: update.prompt_id,
        model: update.model,
        startedAt: now,
        generationBlockIds: [],
        batchOf: {},
      };
      view.rewindable = null;
      view.recoverable = null;
      view.running = true;
      break;
    case "persistent_deadline": {
      const live = ensureLive(view, update.prompt_id, now);
      live.persistentDeadline = update.deadline;
      live.persistentLocal = update.local;
      break;
    }
    case "mcp_connecting":
      ensureLive(view, update.prompt_id, now).mcpConnecting = update.servers.length
        ? update.servers
        : undefined;
      break;
    case "provider_waiting": {
      const live = ensureLive(view, update.prompt_id, now);
      if (update.wait) {
        live.providerWait = update.wait;
        upsertProviderWaitNotice(view, update.prompt_id, update.wait, now);
      } else {
        live.providerWait = undefined;
        clearProviderWaitNotice(view, update.prompt_id);
      }
      break;
    }
    case "fusion_wait":
      break;
    case "generation_started": {
      view.replayingTools = false;
      clearRetryNotice(view, update.prompt_id);
      clearProviderWaitNotice(view, update.prompt_id);
      clearTransientNotice(view, update.prompt_id);
      resolveToolPreviews(view);
      closeReasoning(view, now);
      const live = ensureLive(view, update.prompt_id, now);
      live.mcpConnecting = undefined;
      live.retryWait = undefined;
      live.providerWait = undefined;
      live.reasoningId = undefined;
      live.reasoningIndex = undefined;
      live.reasoningSourceId = undefined;
      live.lastReasoningId = undefined;
      live.textId = undefined;
      live.textIndex = undefined;
      live.pendingText = undefined;
      live.generationBlockIds = [];
      live.generationCommitted = false;
      live.batchOf = {};
      live.previewBatchId = undefined;
      break;
    }
    case "generation_discarded":
    case "generation_retry": {
      clearProviderWaitNotice(view, update.prompt_id);
      clearTransientNotice(view, update.prompt_id);
      resolveToolPreviews(view);
      const live = ensureLive(view, update.prompt_id, now);
      live.providerWait = undefined;
      live.previewBatchId = undefined;
      if (!live.generationCommitted) {
        const ids = new Set(live.generationBlockIds);
        // 仅撤销未提交的文本与思考，保留已持久化的工具、代理消息与历史内容。
        view.blocks = view.blocks.filter(
          (block) => !ids.has(block.id) || (block.kind !== "text" && block.kind !== "reasoning"),
        );
        invalidateActiveToolIndex(view);
        live.textId = undefined;
        live.textIndex = undefined;
        live.pendingText = undefined;
        live.reasoningId = undefined;
        live.reasoningIndex = undefined;
        live.reasoningSourceId = undefined;
        live.lastReasoningId = undefined;
        live.usage = undefined;
        live.generationBlockIds = [];
      }
      if (update.type === "generation_discarded") {
        live.retryWait = undefined;
        clearRetryNotice(view, update.prompt_id);
        break;
      }
      live.retryWait = {
        attempt: update.attempt ?? undefined,
        maxAttempts: update.max_attempts ?? undefined,
      };
      const notice = view.hasRetryNotice
        ? view.blocks.find(
            (block) => block.kind === "status" && block.retryWait?.promptId === update.prompt_id,
          )
        : undefined;
      const retryWait = {
        promptId: update.prompt_id,
        startedAt: now,
        deadline: now + (update.retry_in_ms ?? 0),
        attempt: update.attempt ?? undefined,
        maxAttempts: update.max_attempts ?? undefined,
        reason: update.reason ?? undefined,
      };
      if (notice?.kind === "status") {
        notice.text = update.message;
        notice.retryWait = retryWait;
      } else {
        view.blocks.push({
          kind: "status",
          id: nextId(view),
          tone: "warn",
          text: update.message,
          retryWait,
        });
      }
      view.hasRetryNotice = true;
      break;
    }
    case "assistant_delta": {
      const live = ensureLive(view, update.prompt_id, now);
      const delta = update.delta;
      if (delta.type === "usage") {
        live.usage = delta.usage;
        // 只回填本次响应自己的思考块：没有思考块的响应（上游可能报 0）不动上一块；
        // tool_preview / closeReasoning 清空 reasoningId 后仍通过 lastReasoningId 找到本次响应的思考块。
        const reasoning = findLiveReasoning(view);
        if (reasoning && delta.usage.reasoning_tokens) {
          reasoning.tokens = delta.usage.reasoning_tokens;
        }
      } else if (delta.type === "reasoning") {
        clearProviderWaitNotice(view, update.prompt_id);
        clearTransientNotice(view, update.prompt_id);
        live.providerWait = undefined;
        live.retryWait = undefined;
        const sourceId = update.block_id ?? undefined;
        const block = liveBlock(view, "reasoning");
        if (block?.kind === "reasoning" && block.durationMs === undefined) {
          // 同一响应内连续的思考块合并为一条，跨 block_id 时补段落空行，保持首个 sourceId 不变。
          const newPart =
            sourceId !== undefined &&
            live.reasoningSourceId !== undefined &&
            sourceId !== live.reasoningSourceId;
          block.text = newPart
            ? joinReasoningSegment(block.text, delta.delta)
            : block.text + delta.delta;
          if (sourceId !== undefined) live.reasoningSourceId = sourceId;
        } else {
          closeReasoning(view, now);
          const id = nextId(view);
          view.blocks.push({
            kind: "reasoning",
            id,
            sourceId,
            text: delta.delta,
            startedAt: now,
            atMs: now,
          });
          live.reasoningId = id;
          live.reasoningIndex = view.blocks.length - 1;
          live.reasoningSourceId = sourceId;
          live.lastReasoningId = id;
          trackLiveBlock(view, id);
        }
      } else if (delta.type === "text") {
        if (!delta.delta) break;
        clearProviderWaitNotice(view, update.prompt_id);
        clearTransientNotice(view, update.prompt_id);
        live.providerWait = undefined;
        live.retryWait = undefined;
        const block = liveBlock(view, "text", update.block_id ?? undefined);
        if (block?.kind !== "text") {
          const pending =
            live.pendingTextSourceId === (update.block_id ?? undefined)
              ? live.pendingText
              : undefined;
          const combined = (pending ?? "") + delta.delta;
          if (!combined.trim()) {
            live.pendingText = combined;
            live.pendingTextSourceId = update.block_id ?? undefined;
            break;
          }
          closeReasoning(view, now);
          live.pendingText = undefined;
          const id = nextId(view);
          view.blocks.push({
            kind: "text",
            id,
            sourceId: update.block_id ?? undefined,
            text: combined,
            startMs: now,
            endMs: now,
          });
          live.textId = id;
          live.textIndex = view.blocks.length - 1;
          trackLiveBlock(view, id);
          break;
        }
        closeReasoning(view, now);
        block.text += delta.delta;
        block.endMs = now;
      }
      break;
    }
    case "tool_preview": {
      clearTransientNotice(view, update.prompt_id);
      const live = ensureLive(view, update.prompt_id, now);
      const resolved = resolveActiveToolWithPath(view, update.preview_id);
      let block = resolved?.block;
      let blockPath = resolved?.path;
      if (!block || !isOpenToolStatus(block.status)) {
        closeReasoning(view, now);
        live.textId = undefined;
        live.textIndex = undefined;
        live.pendingText = undefined;
        live.reasoningId = undefined;
        live.reasoningIndex = undefined;
        live.previewBatchId ??= `preview-batch:${view.seq + 1}`;
        block = newTool(
          nextId(view),
          update.preview_id,
          update.name ?? t("tm.tool"),
          "",
          now,
          live.previewBatchId,
        );
        view.blocks.push(block);
        blockPath = [view.blocks.length - 1];
        setActiveToolPath(view, block.toolCallId, blockPath);
        trackLiveBlock(view, block.id);
      }
      block.sourceId = update.preview_id;
      if (update.name) block.name = update.name;
      block.status = "generating";
      block.preview = update.preview;
      if (block.name === "execute") {
        const shifted = syncPreviewChildren(block, update.preview.calls, now);
        if (shifted && blockPath && block.children.length > 0) {
          indexChildTools(view, block.children, blockPath);
        }
      }
      break;
    }
    case "tool_previews_resolved":
      resolveToolPreviews(view, update.calls);
      if (view.live) view.live.previewBatchId = undefined;
      break;
    case "tool_batch_started": {
      const live = ensureLive(view, update.prompt_id, now);
      for (const call of update.calls) {
        live.batchOf[call.tool_call_id] = update.batch_id;
        const block = resolveActiveTool(view, call.tool_call_id);
        if (block && canResumeTool(view, block)) block.batchId = update.batch_id;
      }
      break;
    }
    case "tool_started": {
      // 转发的 work/ 工具启动同样表明对端已恢复执行，需清掉瞬态重试/等待提示。
      clearTransientNotice(view, update.prompt_id);
      // 并行操作与主响应独立提交；它不能截断思考、吞掉空白或让待重试的文字提前定稿。
      if (!update.tool_call_id.startsWith("work/")) {
        closeReasoning(view, now);
        if (view.live) {
          view.live.generationCommitted = true;
          if (!update.parent_tool_call_id) view.live.pendingText = undefined;
        }
      }
      if (update.parent_tool_call_id) {
        const parentFound = resolveActiveToolWithPath(view, update.parent_tool_call_id);
        if (parentFound) {
          const { block: parent, path: parentPath } = parentFound;
          const existingChild = findChildToolWithIndex(parent, update.tool_call_id);
          if (existingChild) {
            const { block: child, index: childIndex } = existingChild;
            startExistingTool(child, update, view.live);
            setActiveToolPath(view, update.tool_call_id, [...parentPath, childIndex]);
            break;
          }
          const { block, reused, index, shifted } = adoptOrInsertChild(parent, {
            toolCallId: update.tool_call_id,
            name: update.name,
            arguments: update.arguments,
            now,
            batchId: view.live?.batchOf[update.tool_call_id],
            createId: () => nextId(view),
          });
          if (shifted) indexChildTools(view, parent.children, parentPath);
          else setActiveToolPath(view, block.toolCallId, [...parentPath, index]);
          if (!reused) trackLiveBlock(view, block.id);
          break;
        }
      }
      const existing = resolveTopLevelTool(view, update.tool_call_id);
      if (existing && canResumeTool(view, existing.block)) {
        const { block: tool, index } = existing;
        startExistingTool(tool, update, view.live);
        setActiveToolPath(view, update.tool_call_id, [index]);
        break;
      }
      const block = newTool(
        nextId(view),
        update.tool_call_id,
        update.name,
        update.arguments,
        now,
        view.live?.batchOf[update.tool_call_id],
      );
      view.blocks.push(block);
      setActiveToolPath(view, block.toolCallId, [view.blocks.length - 1]);
      trackLiveBlock(view, block.id);
      break;
    }
    case "tool_finished": {
      let block: ToolBlock | undefined;
      let blockPath: number[] | undefined;
      if (update.parent_tool_call_id) {
        const parentFound = resolveActiveToolWithPath(view, update.parent_tool_call_id);
        if (parentFound) {
          const { block: parent, path: parentPath } = parentFound;
          const existingChild = findChildToolWithIndex(parent, update.tool_call_id);
          if (existingChild) {
            block = existingChild.block;
            blockPath = [...parentPath, existingChild.index];
          } else {
            const adopted = adoptOrInsertChild(parent, {
              toolCallId: update.tool_call_id,
              name: update.name,
              arguments: update.arguments,
              now,
              createId: () => nextId(view),
            });
            block = adopted.block;
            blockPath = [...parentPath, adopted.index];
            if (adopted.shifted) indexChildTools(view, parent.children, parentPath);
            if (!adopted.reused) trackLiveBlock(view, block.id);
          }
        }
      } else {
        const found = resolveTopLevelTool(view, update.tool_call_id);
        if (
          found &&
          (canResumeTool(view, found.block) ||
            (found.block.job && found.block.result === undefined))
        ) {
          block = found.block;
          blockPath = [found.index];
        }
      }
      if (!block) {
        // 手动 !命令由 bash_started 建块，完成事件按 toolCallId 回填 output，
        // 不再另起一条重复的 tool 行。
        let bash: Block | undefined;
        for (let index = view.blocks.length - 1; index >= 0; index--) {
          const item = view.blocks[index];
          if (item.kind === "bash" && item.toolCallId === update.tool_call_id) {
            bash = item;
            break;
          }
        }
        if (bash?.kind === "bash") {
          bash.output = update.display ?? update.result.content;
          if (!bash.job || jobActive(bash.job)) {
            bash.status = update.status;
            bash.isError = update.status === "cancelled" ? false : update.result.is_error;
            if (update.duration_ms != null) bash.durationMs = update.duration_ms;
          }
          break;
        }
        const nested = resolveActiveToolWithPath(view, update.tool_call_id, false);
        if (nested && canResumeTool(view, nested.block)) {
          block = nested.block;
          blockPath = nested.path;
        } else {
          block = newTool(
            nextId(view),
            update.tool_call_id,
            update.name,
            update.arguments,
            now,
            view.live?.batchOf[update.tool_call_id],
          );
          view.blocks.push(block);
          blockPath = [view.blocks.length - 1];
          trackLiveBlock(view, block.id);
        }
      }
      block.name = update.name;
      block.arguments = update.arguments;
      block.preview = undefined;
      block.planned = undefined;
      const prunedPlanned = pruneToolPlannedChildren(block);
      if (prunedPlanned && blockPath && block.children.length > 0) {
        indexChildTools(view, block.children, blockPath);
      }
      block.result = update.display ?? update.result.content;
      block.images = update.result.images ?? [];
      block.awaitingPermission = false;
      // 后台/前台进程若已先落终态，迟到的 tool_finished 不能把已停止或异常状态覆写回去。
      if (block.job && !jobActive(block.job)) {
        attachJob(block, block.job);
      } else {
        block.status = update.status;
        block.isError = update.result.is_error;
        block.durationMs = update.duration_ms ?? undefined;
      }
      deleteActiveToolPath(view, update.tool_call_id);
      if (update.diff) {
        block.diff = update.diff;
        const workspaceDiff = filterWorkspaceDiff(update.diff);
        if (workspaceDiff) {
          view.diffs.push({
            toolCallId: update.tool_call_id,
            name: update.name,
            atMs: now,
            diff: workspaceDiff,
          });
        }
      }
      break;
    }
    case "bash_started":
      view.blocks.push({
        kind: "bash",
        id: nextId(view),
        toolCallId: update.tool_call_id,
        command: update.command.command,
        excludeFromContext: update.command.exclude_from_context || undefined,
        atMs: now,
      });
      break;
    case "tool_progress": {
      const block = resolveActiveTool(view, update.tool_call_id);
      if (block) block.progress = update.rows;
      break;
    }
    case "permission_requested": {
      const block = resolveActiveTool(view, update.tool_call_id);
      if (block) block.awaitingPermission = true;
      break;
    }
    case "permission_resolved":
      for (const block of view.blocks) {
        if (block.kind === "tool" && block.awaitingPermission) block.awaitingPermission = false;
      }
      break;
    case "prompt_rewound":
      removeRewoundBlocks(view, update.replayed_tools);
      break;
    case "prompt_finished": {
      view.replayingTools = false;
      clearCompactionPlaceholder(view);
      clearRetryNotice(view, update.prompt_id);
      clearProviderWaitNotice(view, update.prompt_id);
      clearTransientNotice(view, update.prompt_id);
      resolveToolPreviews(view);
      closeReasoning(view, now);
      const live = view.live;
      // 最后一轮的正文与思考以权威 message 为准；纯空白（如工具前换行）不作为正文块落入对话流。
      const rawText = messageText(update.message);
      const text = rawText.trim() ? rawText : "";
      const reasoningSegments = collectReasoningSegments(update.message.content);
      if (live) {
        const ids = new Set(live.generationBlockIds);
        const texts = view.blocks.filter(
          (block): block is Extract<Block, { kind: "text" }> =>
            block.kind === "text" && ids.has(block.id),
        );
        const tail = update.message.content.at(-1);
        const missing =
          text || !live.generationCommitted
            ? reconcileGenerationText(texts, text, tail && "Text" in tail ? tail.Text : undefined)
            : "";
        if (
          reasoningSegments.length > 0 &&
          !reconcileGenerationReasoning(view, reasoningSegments)
        ) {
          for (const segment of reasoningSegments) {
            const id = nextId(view);
            view.blocks.push({ kind: "reasoning", id, text: segment, atMs: now });
            live.generationBlockIds.push(id);
          }
        }
        if (missing) {
          const id = nextId(view);
          view.blocks.push({
            kind: "text",
            id,
            text: missing,
            entryId: live.generationCommitted ? live.lastAssistantEntryId : undefined,
            startMs: now,
            endMs: now,
          });
          live.generationBlockIds.push(id);
        }
      } else if (text) {
        view.blocks.push({ kind: "text", id: nextId(view), text, startMs: now, endMs: now });
      }
      // 还挂着的工具调用随提示一起收尾。
      for (const block of view.blocks) {
        if (block.kind === "tool" && block.status === "running") {
          block.status = "cancelled";
          deleteActiveToolPath(view, block.toolCallId);
        }
      }
      const footerId = nextId(view);
      view.blocks.push({
        kind: "footer",
        id: footerId,
        entryId: live?.lastAssistantEntryId,
        model: live?.model,
        durationMs: live ? now - live.startedAt : undefined,
        finishReason: update.finish_reason,
        atMs: now,
      });
      view.rewindable = {
        promptId: live?.promptId ?? update.prompt_id,
        blockIds: live ? [...live.generationBlockIds] : [],
        footerId,
      };
      view.live = null;
      view.running = false;
      break;
    }
    case "guard_notice":
      if (update.terminal) {
        clearRetryNotice(view, update.prompt_id);
        clearProviderWaitNotice(view, update.prompt_id);
        clearTransientNotice(view, update.prompt_id);
        if (view.live) {
          view.live.retryWait = undefined;
          view.live.providerWait = undefined;
        }
        resolveToolPreviews(view);
      }
      if (update.transient && !update.terminal) {
        const existing = view.hasTransientNotice
          ? view.blocks.find(
              (block) => block.kind === "status" && block.transient?.promptId === update.prompt_id,
            )
          : undefined;
        if (existing?.kind === "status") {
          existing.text = update.message;
        } else {
          view.blocks.push({
            kind: "status",
            id: nextId(view),
            tone: "warn",
            text: update.message,
            transient: { promptId: update.prompt_id },
          });
        }
        view.hasTransientNotice = true;
      } else {
        pushPromptStatus(
          view,
          update.prompt_id,
          update.terminal ? "error" : "warn",
          update.message,
        );
      }
      break;
    case "error": {
      clearRetryNotice(view, update.prompt_id);
      clearProviderWaitNotice(view, update.prompt_id);
      clearTransientNotice(view, update.prompt_id);
      if (view.live) {
        view.live.retryWait = undefined;
        view.live.providerWait = undefined;
      }
      resolveToolPreviews(view);
      const message = update.message.trim();
      if (message) {
        pushPromptStatus(view, update.prompt_id, "error", message, update.retryable);
      }
      break;
    }
    case "plugin_notice":
      view.pluginNotice = { plugin: update.plugin, code: update.code, message: update.message };
      pushStatus(
        view,
        "warn",
        t("tm.plugin_disabled", {
          plugin: update.plugin,
          code: update.code,
          message: update.message,
        }),
      );
      break;
    case "degradation_notice": {
      const existing = view.blocks.find(
        (block) => block.kind === "status" && block.degradation?.wave_id === update.notice.wave_id,
      );
      if (update.notice.dismissed) {
        if (existing) {
          view.blocks = view.blocks.filter((block) => block !== existing);
        }
        break;
      }
      if (existing?.kind === "status") {
        existing.degradation = update.notice;
        existing.text = update.notice.summary;
      } else {
        view.blocks.push(
          degradationStatusBlock(nextId(view), update.entry_id, update.at_ms, update.notice),
        );
      }
      break;
    }
    case "degradation_dismissed":
      view.blocks = view.blocks.filter(
        (block) => !(block.kind === "status" && block.degradation?.wave_id === update.wave_id),
      );
      break;
    case "title_changed":
      view.info.title = update.title;
      break;
    case "worktree_prepare_progress":
      view.worktreeProgress = {
        phase: update.phase,
        detail: update.detail ?? undefined,
      };
      break;
    case "worktree_changed":
      view.info.worktree = update.worktree ?? undefined;
      if (update.cwd) {
        view.info.cwd = update.cwd;
      }
      if (update.worktree?.status !== "preparing") {
        view.worktreeProgress = null;
      }
      break;
    case "lock_changed":
      view.holder = update.lock ?? null;
      break;
    case "permission_changed":
      view.info.permission = update.permission;
      break;
    case "engine_changed":
      view.info.engine = update.engine;
      break;
    case "autonomy_changed":
      view.info.autonomy = update.autonomy;
      break;
    case "plan_mode_changed":
      // 预选非关闭档时，内核先通知进入 Plan，再通知 Grill 档位。
      if (!update.active || view.enteringPlan === "off") view.enteringPlan = undefined;
      view.planSubmitted = false;
      view.info.plan_active = update.active;
      if (!update.active) {
        view.info.grill = "off";
        view.grillDecisions = [];
      }
      break;
    case "grill_changed":
      view.enteringPlan = undefined;
      view.info.grill = update.intensity;
      break;
    case "grill_decisions_updated":
      view.grillDecisions = update.decisions;
      break;
    case "fast_mode_changed":
      view.info.fast_mode = update.enabled;
      break;
    case "model_changed":
      view.info.model = update.model;
      break;
    case "todo_changed":
      view.todos = update.phases;
      break;
    case "todo_reminder": {
      const id = nextId(view);
      view.blocks.push({
        kind: "status",
        id,
        tone: "info",
        label: "Todo",
        text: t("tm.todo_reminder", { n: update.open_items }),
      });
      trackLiveBlock(view, id);
      break;
    }
    case "plan_review_updated": {
      const index = view.planReviews.findIndex(
        (item) => item.review_id === update.review.review_id,
      );
      if (index < 0) view.planReviews.push(update.review);
      else view.planReviews[index] = update.review;
      break;
    }
    case "plan_impossible": {
      view.planSubmitted = true;
      const review = view.planReviews.find(
        (item) => item.review_id === update.conclusion.review_id,
      );
      if (review) review.impossible = update.conclusion;
      break;
    }
    case "plan_submitted": {
      view.planSubmitted = true;
      const plan = update.plan;
      const index = view.plans.findIndex((item) => item.plan_id === plan.plan_id);
      if (index >= 0) view.plans[index] = plan;
      else view.plans.push(plan);
      view.blocks.push({
        kind: "plan",
        id: nextId(view),
        planId: plan.plan_id,
        title: plan.title,
        path: plan.path,
        version: plan.version ?? 0,
        atMs: now,
      });
      break;
    }
    // 同一计划的投影被改写（批注、被取代、批准）：只换状态，不新增块。
    case "plan_updated": {
      const plan = update.plan;
      const index = view.plans.findIndex((item) => item.plan_id === plan.plan_id);
      if (index >= 0) view.plans[index] = plan;
      else view.plans.push(plan);
      break;
    }
    case "context_compaction_started": {
      // 手动压缩的快照可能先于模型压缩的开始事件到达。
      if (view.compactingId) break;
      const id = nextId(view);
      view.blocks.push({
        kind: "status",
        id,
        tone: "info",
        text: t("tm.compacting"),
        compaction: { phase: "running" },
      });
      view.compactingId = id;
      break;
    }
    case "context_compacted": {
      const entryId = update.entry_id ?? undefined;
      const restored = entryId
        ? view.blocks.find((block) => block.kind === "status" && block.entryId === entryId)
        : undefined;
      // 快照可能已经带回 checkpoint，但压缩操作尚未发出终态：合并历史条目并移除占位。
      if (restored) clearCompactionPlaceholder(view);
      const block = restored ?? view.blocks.findLast((item) => item.id === view.compactingId);
      if (block?.kind === "status") {
        Object.assign(block, completedCompaction(block.id, entryId, update));
      } else {
        view.blocks.push(completedCompaction(nextId(view), entryId, update));
      }
      view.compactingId = null;
      break;
    }
    case "context_compaction_failed": {
      const text = t("tm.compact_failed", { error: update.message });
      const block = view.blocks.find((item) => item.id === view.compactingId);
      if (block?.kind === "status") {
        block.text = text;
        block.tone = "error";
        block.compaction = undefined;
      } else {
        const id = nextId(view);
        view.blocks.push({ kind: "status", id, tone: "error", text });
        trackLiveBlock(view, id);
      }
      view.compactingId = null;
      break;
    }
    case "job_started":
    case "job_updated":
      applyJob(view, update.job);
      break;
    case "job_output": {
      const tool = resolveActiveTool(view, update.tool_call_id, false);
      if (tool) tool.liveOutput = update.tail;
      const bash = findBash(view, update.tool_call_id);
      if (bash) bash.liveOutput = update.tail;
      break;
    }
    case "job_finished":
      applyJob(view, update.job);
      break;
    case "job_notified":
      // 通知可能是较早的停滞快照；投递不能让实时任务状态倒退。
      applyJob(view, view.jobs[update.job.job_id] ?? update.job, {
        entryId: update.entry_id,
        atMs: update.at_ms,
      });
      break;
    case "steering_applied":
      if (
        update.entry_id &&
        view.blocks.some((block) => block.kind === "user" && block.entryId === update.entry_id)
      ) {
        break;
      }
      pushUserBlock(view, {
        kind: "user",
        id: nextId(view),
        entryId: update.entry_id ?? undefined,
        text: update.text,
        images: [],
        atMs: now,
      });
      break;
    case "agent_started":
      view.agents[update.agent.id] = update.agent;
      break;
    case "agent_status_changed": {
      const agent = view.agents[update.agent_id];
      if (agent) {
        agent.status = update.status;
        if (update.last_message !== undefined) agent.last_message = update.last_message;
        agent.suspend_reason =
          update.status === "suspended" ? (update.suspend_reason ?? null) : null;
        agent.auto_recovering = update.status === "suspended" && Boolean(update.auto_recovering);
        agent.retry_at_ms = agent.auto_recovering ? (update.retry_at_ms ?? null) : null;
        agent.updated_at_ms = now;
      }
      break;
    }
    case "agent_message":
      view.blocks.push({
        kind: "agent-message",
        id: nextId(view),
        fromId: update.meta.from_id,
        from: update.meta.from_title,
        delivery: update.meta.delivery,
        body: update.body,
        atMs: now,
      });
      break;
    case "agent_result":
      view.blocks.push({
        kind: "agent-result",
        id: nextId(view),
        entryId: update.entry_id,
        meta: update.meta,
        body: update.body,
        atMs: update.at_ms,
      });
      break;
    case "goal_round_message":
      view.blocks.push({
        kind: "goal-round",
        id: nextId(view),
        round: update.meta.round,
        body: update.body,
        atMs: now,
      });
      break;
    case "swarm_wake":
      if (
        !view.blocks.some(
          (block) => block.kind === "swarm-wake" && block.entryId === update.entry_id,
        )
      ) {
        view.blocks.push({
          kind: "swarm-wake",
          id: nextId(view),
          entryId: update.entry_id,
          swarmId: update.meta.swarm_id,
          wakeKind: update.meta.kind,
          head: update.meta.head ?? undefined,
          body: update.body,
          atMs: update.at_ms,
        });
      }
      break;
    case "goal_changed":
      view.goal = update.goal ?? null;
      break;
    case "fusion_pending_changed":
      view.fusionPending = update.pending;
      break;
    case "boost_changed":
      if (view.boost?.suspended && !update.boost) view.recoverable = null;
      view.boost = update.boost ?? null;
      view.boostDismissed = false;
      break;
    case "turbo_changed":
      if (view.turbo?.task_id === update.turbo.task_id && view.turbo.version > update.turbo.version)
        break;
      view.turbo = update.turbo;
      if (update.turbo.phase === "abandoned" || update.turbo.phase === "delivered")
        view.recoverable = null;
      break;
    case "swarm_changed": {
      const prev = view.swarm;
      const next = update.summary;
      if (
        prev &&
        prev.swarm_id === next.swarm_id &&
        prev.root_id === next.root_id &&
        prev.title === next.title &&
        prev.phase === next.phase &&
        prev.revision === next.revision &&
        prev.version === next.version &&
        prev.head === next.head &&
        prev.paused === next.paused &&
        prev.automatic === next.automatic &&
        (prev.pulse?.members ?? 0) === (next.pulse?.members ?? 0) &&
        (prev.pulse?.working ?? 0) === (next.pulse?.working ?? 0) &&
        (prev.pulse?.queued ?? 0) === (next.pulse?.queued ?? 0) &&
        (prev.pulse?.interrupted ?? 0) === (next.pulse?.interrupted ?? 0)
      ) {
        break;
      }
      if (!prev || prev.swarm_id !== next.swarm_id || prev.revision <= next.revision) {
        // 关闭提示后，普通发帖与活动更新不应让它重新弹出。
        if (
          prev?.swarm_id !== next.swarm_id ||
          (!prev.paused && next.paused) ||
          (next.pulse?.interrupted ?? 0) > (prev.pulse?.interrupted ?? 0)
        ) {
          view.swarmRecoveryDismissed = false;
        }
        view.swarm = next;
      }
      break;
    }
    case "swarm_activity_changed":
      break;
    default:
      break;
  }
}

/** 用 `session/attach` 的 `LiveOperationSnapshot` 重建尚未落库的实时运行态块。 */
export function hydrateLiveOperation(
  view: SessionView,
  op: LiveOperationSnapshot | null | undefined,
  now = Date.now(),
): void {
  view.live = null;
  view.rewindable = null;
  view.replayingTools = false;
  clearCompactionPlaceholder(view);
  // 重连/切标签水合已启动的 prompt/retry 时，与实时 prompt_started 保持同一口径：
  // 清除同轮历史中上一回失败遗留的终态错误与错误尾注，避免恢复后旧报错再次冒出。
  if (
    op &&
    (op.kind === "prompt" || op.kind === "retry") &&
    (op.prompt_id ||
      op.pending_text ||
      op.pending_reasoning ||
      op.pending_blocks?.length ||
      op.active_tools?.length)
  ) {
    clearTrailingTurnErrors(view);
  }
  rebuildViewIndexes(view);
  if (!op) {
    view.running = false;
    view.activeOperationId = null;
    view.activeOperationKind = null;
    return;
  }
  view.running = true;
  view.activeOperationId = op.operation_id;
  view.activeOperationKind = op.kind;

  if (op.kind === "bash") {
    for (const tool of op.active_tools ?? []) {
      let command = tool.arguments;
      let excludeFromContext = false;
      try {
        const parsed = JSON.parse(tool.arguments) as {
          command?: string;
          exclude_from_context?: boolean;
        };
        if (typeof parsed.command === "string") command = parsed.command;
        excludeFromContext = Boolean(parsed.exclude_from_context);
      } catch {
        // 解析失败时保留原始参数文本
      }
      view.blocks.push({
        kind: "bash",
        id: nextId(view),
        toolCallId: tool.tool_call_id,
        command,
        excludeFromContext,
        status: "running",
        atMs: tool.started_at_ms ?? op.started_at_ms,
      });
    }
    return;
  }

  if (op.compacting) applyUpdate(view, { type: "context_compaction_started" }, now);

  if (op.kind !== "prompt" && op.kind !== "retry") return;

  const promptId = op.prompt_id ?? op.operation_id;
  const live: LiveTurn = {
    promptId,
    model: op.model ?? view.info.model,
    startedAt: op.started_at_ms,
    generationBlockIds: [],
    batchOf: {},
    persistentDeadline: op.persistent_deadline ?? undefined,
    persistentLocal: op.persistent_local,
    mcpConnecting:
      op.mcp_connecting && op.mcp_connecting.length > 0 ? op.mcp_connecting : undefined,
  };
  view.live = live;

  const pending = op.pending_blocks ?? [];
  if (pending.length === 0 && op.pending_reasoning) {
    const id = nextId(view);
    view.blocks.push({
      kind: "reasoning",
      id,
      text: op.pending_reasoning,
      startedAt: op.reasoning_started_at_ms ?? op.started_at_ms,
      atMs: op.reasoning_started_at_ms ?? op.started_at_ms,
    });
    live.reasoningId = id;
    live.reasoningIndex = view.blocks.length - 1;
    live.lastReasoningId = id;
    live.generationBlockIds.push(id);
  }

  if (pending.length === 0 && op.pending_text) {
    if (op.pending_text.trim()) {
      const id = nextId(view);
      view.blocks.push({
        kind: "text",
        id,
        text: op.pending_text,
        startMs: op.started_at_ms,
        endMs: now,
      });
      live.textId = id;
      live.textIndex = view.blocks.length - 1;
      live.generationBlockIds.push(id);
    } else {
      live.pendingText = op.pending_text;
    }
  }

  // 会话事件序号只用于恢复服务端已经确定的顺序，不与浏览器时钟比较。
  const items = [...pending, ...(op.active_tools ?? [])].sort(
    (a, b) => (a.sequence ?? 0) - (b.sequence ?? 0),
  );
  for (const tool of items) {
    if ("delta" in tool) {
      const at =
        tool.delta.type === "reasoning" &&
        !live.lastReasoningId &&
        op.reasoning_started_at_ms != null
          ? op.reasoning_started_at_ms
          : now;
      applyUpdate(
        view,
        { type: "assistant_delta", prompt_id: promptId, block_id: tool.id, delta: tool.delta },
        at,
      );
      continue;
    }
    if (tool.batch_id) live.batchOf[tool.tool_call_id] = tool.batch_id;
    const toolId =
      tool.status === "previewing" ? (tool.preview_id ?? tool.tool_call_id) : tool.tool_call_id;
    const candidate =
      resolveActiveToolWithPath(view, toolId) ?? resolveActiveToolWithPath(view, tool.tool_call_id);
    // 刚落库、尚无回执的调用在历史里标作取消。新一轮同名调用不能拿走已有回执。
    const existingFound =
      candidate &&
      (isOpenToolStatus(candidate.block.status) ||
        (candidate.block.status === "cancelled" &&
          candidate.block.result === undefined &&
          !candidate.block.historyResult))
        ? candidate
        : undefined;
    const existing = existingFound?.block;
    const block =
      existing ??
      newTool(
        nextId(view),
        toolId,
        tool.name,
        tool.arguments,
        tool.started_at_ms ?? now,
        tool.batch_id ?? undefined,
      );
    block.sourceId ??= tool.preview_id ?? undefined;
    block.status = tool.status === "previewing" ? "generating" : "running";
    if (tool.preview) {
      block.preview = tool.preview;
      if (block.name === "execute") {
        const shifted = syncPreviewChildren(block, tool.preview.calls, tool.started_at_ms ?? now);
        if (shifted && existingFound && block.children.length > 0) {
          indexChildTools(view, block.children, existingFound.path);
        }
      }
    }
    if (tool.progress && tool.progress.length > 0) block.progress = tool.progress;
    const parentFound = tool.parent_tool_call_id
      ? resolveActiveToolWithPath(view, tool.parent_tool_call_id)
      : undefined;
    if (!existing) {
      if (parentFound) {
        parentFound.block.children.push(block);
        setActiveToolPath(view, block.toolCallId, [
          ...parentFound.path,
          parentFound.block.children.length - 1,
        ]);
      } else {
        view.blocks.push(block);
        setActiveToolPath(view, block.toolCallId, [view.blocks.length - 1]);
      }
      live.generationBlockIds.push(block.id);
    } else if (existingFound) {
      setActiveToolPath(view, block.toolCallId, existingFound.path);
    }
  }

  if (op.retry_notice) {
    const retryStartedAt = op.retry_notice.at_ms ?? now;
    live.retryWait = {
      attempt: op.retry_notice.attempt ?? undefined,
      maxAttempts: op.retry_notice.max_attempts ?? undefined,
    };
    view.blocks.push({
      kind: "status",
      id: nextId(view),
      tone: "warn",
      text: op.retry_notice.message,
      retryWait: {
        promptId,
        startedAt: retryStartedAt,
        deadline: retryStartedAt + (op.retry_notice.retry_in_ms ?? 0),
        attempt: op.retry_notice.attempt ?? undefined,
        maxAttempts: op.retry_notice.max_attempts ?? undefined,
        reason: op.retry_notice.reason ?? undefined,
      },
    });
    view.hasRetryNotice = true;
  }

  if (op.provider_wait) {
    live.providerWait = op.provider_wait;
    upsertProviderWaitNotice(view, promptId, op.provider_wait, now);
  }

  if (op.guard_notice) {
    const isTransient = Boolean(op.guard_notice.transient && !op.guard_notice.terminal);
    view.blocks.push({
      kind: "status",
      id: nextId(view),
      tone: op.guard_notice.terminal ? "error" : "warn",
      text: op.guard_notice.message,
      ...(isTransient ? { transient: { promptId } } : {}),
    });
    if (isTransient) view.hasTransientNotice = true;
  }
}

/**
 * 用 `session/attach` 的 `last_outcome` 为末尾失败轮次补齐报错正文。
 * 历史条目已自带进程内 `entry.error` 或末尾轮次已正常完成时不重复注入。
 */
export function hydrateLastOutcome(
  view: SessionView,
  outcome: OperationOutcomeSummary | null | undefined,
): void {
  if (!outcome || view.running || view.live) return;
  if (outcome.phase !== "failed") return;
  if (outcome.kind !== "prompt" && outcome.kind !== "retry") return;
  const message = outcome.error?.trim();
  if (!message || hasTrailingTurnError(view.blocks)) return;
  for (let index = view.blocks.length - 1; index >= 0; index--) {
    const block = view.blocks[index];
    if (block.kind === "user" || block.kind === "bash") break;
    if (block.kind === "footer") {
      if (!isErrorFooter(block)) return;
      break;
    }
  }
  insertTrailingTurnError(view, message);
}

/** 断线时收尾：仅用于单元测试或明确本地中止场景；正常断线不再调用此函数。 */
export function interruptLive(view: SessionView): void {
  clearCompactionPlaceholder(view);
  clearRetryNotice(view);
  clearProviderWaitNotice(view);
  clearTransientNotice(view);
  resolveToolPreviews(view);
  if (!view.live && !view.running) return;
  const live = view.live;
  const now = Date.now();
  closeReasoning(view, now);
  for (const block of view.blocks) {
    if (block.kind === "tool" && block.status === "running") {
      block.status = "cancelled";
      deleteActiveToolPath(view, block.toolCallId);
    }
  }
  view.blocks.push({
    kind: "footer",
    id: nextId(view),
    model: live?.model,
    durationMs: live ? now - live.startedAt : undefined,
    finishReason: "Interrupted",
    atMs: now,
  });
  view.live = null;
  view.running = false;
}

/**
 * 用户消息落入视图：上一条用户消息之后、尚未手动展开或折叠的本地 Note 收成单行摘要。
 * 更早的 Note 已在各自之后的用户消息落入时结算，回扫到上一条用户块即可停止。
 */
function pushUserBlock(view: SessionView, block: Extract<Block, { kind: "user" }>): void {
  for (let index = view.blocks.length - 1; index >= 0; index--) {
    const item = view.blocks[index];
    if (item.kind === "user") break;
    if (item.kind === "note" && item.open === undefined) item.open = false;
  }
  view.blocks.push(block);
}

export function appendLocalUser(
  view: SessionView,
  text: string,
  images: ImageSource[],
  attachments: UserAttachment[] = [],
): string {
  const id = nextId(view);
  view.preStartRejected = false;
  pushUserBlock(view, {
    kind: "user",
    id,
    text,
    images,
    imageNumbers: images.map((_, index) => (view.userImageCount ?? 0) + index + 1),
    attachments,
    atMs: Date.now(),
  });
  return id;
}

/** 仅当本端乐观插入的用户气泡尚未持久化且未启动回复时撤回，避免留下幽灵气泡。 */
export function rollbackLocalUser(view: SessionView, blockId: string): boolean {
  if (view.live) return false;
  const index = view.blocks.findIndex(
    (block) => block.kind === "user" && block.id === blockId && !block.entryId,
  );
  if (index < 0 || index !== view.blocks.length - 1) return false;
  view.blocks.splice(index, 1);
  return true;
}

export function appendLocalStatus(view: SessionView, tone: StatusTone, text: string): void {
  pushStatus(view, tone, text);
}

export function finishLabel(reason: FinishReason | undefined): string {
  if (!reason) return "";
  if (typeof reason === "object") return reason.Other;
  const labels: Record<string, MsgKey> = {
    Length: "finish.Length",
    Cancelled: "finish.Cancelled",
    Interrupted: "finish.Interrupted",
    LoopDetected: "finish.LoopDetected",
    MaxTurns: "finish.MaxTurns",
    ContentFilter: "finish.ContentFilter",
    Refusal: "finish.Refusal",
    PauseTurn: "finish.PauseTurn",
  };
  const key = labels[reason];
  return key ? t(key) : ["Stop", "StopSequence", "ToolCalls"].includes(reason) ? "" : reason;
}

const FAILURE_CATEGORY_KEY: Partial<Record<PromptFailure["category"], MsgKey>> = {
  transport: "th.failure_cat_transport",
  api: "th.failure_cat_api",
  stream: "th.failure_cat_stream",
  decode: "th.failure_cat_decode",
  encode: "th.failure_cat_encode",
  capacity: "th.failure_cat_capacity",
  persistent: "th.failure_cat_persistent",
  guard: "th.failure_cat_guard",
  validation: "th.failure_cat_validation",
  session: "th.failure_cat_session",
  io: "th.failure_cat_io",
  protocol: "th.failure_cat_protocol",
  tool: "th.failure_cat_tool",
};

const FAILURE_PHASE_KEY: Partial<Record<PromptFailure["phase"], MsgKey>> = {
  preparation: "th.failure_phase_preparation",
  request: "th.failure_phase_request",
  stream: "th.failure_phase_stream",
  compaction: "th.failure_phase_compaction",
  tool_dispatch: "th.failure_phase_tool_dispatch",
  local: "th.failure_phase_local",
};

/** 将持久化的脱敏诊断字段拼成紧凑的一行说明；全为 unknown 且无附加字段时返回空串。 */
export function formatPromptFailure(failure: PromptFailure): string {
  const parts: string[] = [];
  if (failure.http_status != null) {
    parts.push(`HTTP ${failure.http_status}`);
  }
  const catKey = FAILURE_CATEGORY_KEY[failure.category];
  if (catKey) parts.push(t(catKey));
  const redundantPhase =
    (failure.category === "stream" && failure.phase === "stream") ||
    (failure.category === "tool" && failure.phase === "tool_dispatch") ||
    (failure.category === "api" && failure.phase === "request") ||
    ((failure.category === "validation" ||
      failure.category === "io" ||
      failure.category === "session") &&
      failure.phase === "local");
  const phaseKey = !redundantPhase ? FAILURE_PHASE_KEY[failure.phase] : undefined;
  if (phaseKey) parts.push(t(phaseKey));
  if (failure.attempts != null && failure.attempts > 0) {
    parts.push(
      failure.attempts === 1
        ? t("th.failure_attempt_one")
        : t("th.failure_attempts", { n: failure.attempts }),
    );
  }
  if (failure.retryable != null) {
    parts.push(t(failure.retryable ? "th.failure_retryable" : "th.failure_non_retryable"));
  }
  return parts.join(" · ");
}

/** 异常结束或中断轮次的外层单行提示文案与语义级别。 */
export function incompleteNoticeInfo(
  reason: FinishReason | undefined,
  failure?: PromptFailure,
): {
  text: string;
  tone: "warn" | "error";
} {
  if (!reason) return { text: t("th.incomplete_interrupted"), tone: "warn" };
  if (typeof reason === "object") {
    if (reason.Other === "error") {
      const detail = failure ? formatPromptFailure(failure) : "";
      return {
        text: detail ? `${t("th.incomplete_error")} · ${detail}` : t("th.incomplete_error"),
        tone: "error",
      };
    }
    if (reason.Other === "compacted") return { text: t("th.incomplete_compacted"), tone: "warn" };
    if (reason.Other === "suspended") return { text: t("th.incomplete_suspended"), tone: "warn" };
    return { text: t("th.incomplete_reason", { reason: reason.Other }), tone: "warn" };
  }
  switch (reason) {
    case "Cancelled":
      return { text: t("th.incomplete_cancelled"), tone: "warn" };
    case "Interrupted":
      return { text: t("th.incomplete_interrupted"), tone: "warn" };
    case "Length":
      return { text: t("th.incomplete_length"), tone: "warn" };
    case "LoopDetected":
      return { text: t("th.incomplete_loop"), tone: "error" };
    case "MaxTurns":
      return { text: t("th.incomplete_max_turns"), tone: "warn" };
    case "ContentFilter":
      return { text: t("th.incomplete_content_filter"), tone: "error" };
    case "Refusal":
      return { text: t("th.incomplete_refusal"), tone: "error" };
    case "PauseTurn":
      return { text: t("th.incomplete_paused"), tone: "warn" };
    default:
      return { text: t("th.incomplete_reason", { reason }), tone: "warn" };
  }
}
