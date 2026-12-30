// moc 插件宿主 API 的类型声明（`crates/moc-plugin/js/moc.d.ts`）。
//
// 用法：把本文件拷到插件目录下的 `moc.d.ts`，插件 `index.js` 顶部写
//   /** @type {import("./moc").Plugin} */
// 编辑器即可对 `export default` 与 `ctx`、`input` 给出提示。运行时不需要本文件。
//
// 这里的每个函数在 moc 里都是**同步**的：宿主在插件专用线程里跑 QuickJS，
// 跨边界调用会阻塞该线程直到返回。`run`/`prompt`/`activate` 可以是 async，
// 但内部的 `tools.call` 仍然是同步返回。

/** 宿主 API 版本；当前为 `"2"`。 */
export const version: string;

/**
 * 当前会话快照。每次调用都重新读取，不缓存。
 */
export function session(): Session;
export namespace session {
  /** 当前调用所属会话的插件私有 KV；读取对象深冻结，修改后须整值赋回。 */
  const state: Record<string, JsonValue | undefined>;
}

export type JsonValue = null | boolean | number | string | JsonValue[] | { [key: string]: JsonValue };

export interface ConfigDefinition {
  type: "bool" | "integer" | "number" | "text" | "secret" | "multiline" | "strings" | "object" | "choice";
  label?: string;
  description?: string;
  default?: JsonValue;
  /** 仅 choice 类型提供，必须是非空、不重复的字符串数组。 */
  choices?: string[];
}

/** 配置仅可操作本插件命名空间；所有方法同步。 */
export const config: {
  /** 只允许模块顶层注册；activate 和其它回调中注册会报错。 */
  register(key: string, definition: ConfigDefinition): void;
  /** 返回有效配置或声明默认值；均未设置时返回 undefined，读取对象深冻结。 */
  get(key: string): JsonValue | undefined;
  /** 写回插件安装来源所属配置文件；null 删除该层显式值，重新继承。 */
  set(key: string, value: JsonValue): void;
};

/** `agents.registerPreset` 的 preset 定义。 */
export interface AgentPresetDefinition {
  /** 稳定标识：小写字母开头的小写字母/数字/连字符，1–64 字节。spawn 时按名选用。 */
  name: string;
  /** 展示给主代理的角色用途与功能边界。 */
  description: string;
  /** 固定模型 selector；省略/inherit 继承父模型，none 禁用。spawn 不能覆盖。 */
  model?: string;
  /** 注入子代理系统块的提示片段（非空，≤4000 字符）；模型可见文本请用英文。 */
  systemPrompt: string;
  /** 只读角色（默认 false）。禁用内置文件写入，沙盒内 Bash 只能写入临时目录和允许的开发缓存。 */
  readOnly?: boolean;
  /**
   * 工具面策略。`allow` 是白名单（`yield` 由宿主保留，无需列入）、`deny` 是
   * 拒绝列表，两者互斥；省略则不限制工具面。preset 只能收缩不能放大：
   * 方言、模式契约与权限检查原样生效。
   */
  tools?: { allow?: string[]; deny?: string[] };
}

/**
 * 子代理 preset 注册：一套固定的系统提示片段 + 工具面策略。
 *
 * 只能在模块顶层调用；activate 与回调中注册会报错。spawn 时按名选用并把
 * 定义快照进子代理会话——之后卸载插件不影响已存在的会话。与内置 preset
 * 同名时内置优先。
 */
export const agents: {
  registerPreset(definition: AgentPresetDefinition): void;
};

/** 写 moc 日志；`RUST_LOG=moc_plugin=debug` 时能看到 debug。 */
export const log: {
  debug(...parts: unknown[]): void;
  info(...parts: unknown[]): void;
  warn(...parts: unknown[]): void;
  error(...parts: unknown[]): void;
};

/**
 * 调用宿主工具。
 *
 * 只在工具的 `run` 里可用，且只放行 `read`、`grep`、`find`、`web_fetch`；
 * 其它名字，以及在命令、钩子、`prompt`、`activate` 里调用，都会抛
 * `E_PLUGIN_TOOLS_UNAVAILABLE`。
 * 失败以异常形式抛出，异常对象带 `code` 与 `message`。
 */
export const tools: {
  call(
    name: "read" | "grep" | "find" | "web_fetch",
    args?: Record<string, unknown>,
  ): {
    content: string;
    structuredContent?: unknown;
    isError: boolean;
  };
};

/** 一次插件调用时的会话上下文。 */
export interface Session {
  /** 会话 ID。 */
  sessionId: string;
  /** 工作目录绝对路径。 */
  cwd: string;
  /** 混合词表：执行模式非默认时报 `ask`/`plan`，否则报引擎名 `standard`/`ptc`/`clm_experimental`。 */
  mode: string;
  /** `full` | `yolo` | `workspace` | `workspace-only` | `landlock`。 */
  permission: string;
  /** 当前模型选择器（`provider/model`）。 */
  model: string;
  /** 是否在子代理会话里。 */
  isSubagent: boolean;
  /** session ID 与插件名双重隔离；支持读取、赋值、delete、Object.keys。 */
  readonly state: Record<string, JsonValue | undefined>;
}

/** 工具可执行的模式；所有引擎共用，PTC 经 `execute` 调用插件工具。 */
export type ToolMode = "default" | "ask" | "plan";

export interface ToolDefinition {
  /**
   * 工具描述。必填且非空：它会作为工具描述进模型提示，
   * 只写这个工具自己的用法，不要重复通用工具政策。
   */
  description: string;
  /** JSON Schema（`type: "object"`），原样进模型提示；调用时按其中的 `type`、`required`、`properties`、`additionalProperties`、`items`、`enum` 校验参数。 */
  parameters: {
    type: "object";
    properties?: Record<string, unknown>;
    required?: string[];
    [key: string]: unknown;
  };
  /**
   * 该工具在哪些执行模式允许调用；默认 `["default", "ask", "plan"]`。
   *
   * 只影响执行许可与按需发现，不裁剪原生声明或 PTC 常驻签名；插件能做什么仍由
   * `tools.call` 的只读白名单决定。显式值必须是非空模式数组，否则加载失败。
   * 模型可通过 `execute` 发现并调用获准的插件工具，插件内部回调仍受白名单限制。
   */
  modes?: ToolMode[];
  /** 默认 `false`：作为批次屏障，不与其它工具并发。 */
  parallel?: boolean;
  /**
   * 工具实现。`input` 是按 `parameters` 校验过的对象。
   *
   * 返回值：`string` 作为正文；`{content, structuredContent?, isError?}` 作为富结果；
   * 其它 JSON 会被 `JSON.stringify`；`undefined`/`null` 表示空正文。
   * 返回的 Promise 会被等待；永远不会落定的 Promise 报 `E_PLUGIN_STATE`。
   *
   * 抛异常视为插件故障：宿主停用该插件（本进程内）并通知用户，后续调用得到
   * `E_PLUGIN_DISABLED`。要表达「这次调用失败但插件正常」，返回
   * `{ content, isError: true }`。
   */
  run(input: any, ctx: Session): ToolResult | Promise<ToolResult>;
}

/** `run` / 命令的返回类型。 */
export type ToolResult =
  | string
  | undefined
  | null
  | {
      content?: string;
      structuredContent?: unknown;
      isError?: boolean;
    }
  | unknown;

/** 命令参数填写形态：`text` 为自然语言正文（留在命令胶囊外），其余均为非自然语言参数（纳入胶囊且可点开编辑）。 */
export type CommandParamKind = "text" | "path" | "choice" | "number" | "token";

/** `choice` 类型参数的静态子命令 / 枚举候选声明。 */
export interface CommandParamChoiceDefinition {
  /** 填入命令行的字面值（1–64 字节，非空且不含空白，如 `"pause"`、`"edit"`）。 */
  value: string;
  /** 展示名；省略时直接使用 `value`。 */
  label?: string;
  /** 一句话用途说明；可省略。 */
  description?: string;
  /** 选中该子命令后的后续参数（支持最多 4 层嵌套）。 */
  params?: CommandParamDefinition[];
}

/** 斜杠命令的结构化参数声明（与内置命令共用前端补全、二级菜单与命令胶囊编辑能力）。 */
export interface CommandParamDefinition {
  /** 参数标识（1–64 字节，非空且不含空白，如 `"count"`、`"mode"`、`"command"`）。 */
  name: string;
  kind: CommandParamKind;
  /** 是否必填；默认 `false`。 */
  required?: boolean;
  /** 仅 `choice` 可设 `true`：除固定子命令外，还允许直接输入任意自然语言文本。 */
  acceptsText?: boolean;
  /** 参数用途说明；可省略。 */
  description?: string;
  /** 输入框行内占位提示或格式示例；可省略。 */
  placeholder?: string;
  /** 可选参数留空时的默认行为说明；可省略。 */
  defaultBehavior?: string;
  /** 仅 `choice` 必填：非空、不重复的子命令 / 枚举候选列表。 */
  choices?: CommandParamChoiceDefinition[];
}

export interface CommandDefinition {
  /** 命令描述，前端补全表里显示。 */
  description: string;
  /** 用法提示，例如 `"[称呼]"`；可省略。 */
  usage?: string;
  /** 可选结构化参数声明；提供后前端按内置命令同等能力呈现补全与可编辑命令胶囊。 */
  params?: CommandParamDefinition[];
  /** `args` 是命令名之后的原始文本，未分词。 */
  run(args: string, ctx: Session): ToolResult | Promise<ToolResult>;
}

/** `beforeToolCall` 的事件。 */
export interface BeforeToolCallEvent {
  /** 工具名（内置、MCP 或插件工具）。 */
  name: string;
  /** 本次调用的参数。 */
  arguments: Record<string, unknown>;
}

/** `beforeToolCall` 的返回：拒绝、改写，或什么都不做。 */
export type BeforeToolCallResult =
  | undefined
  | null
  | {
      /** 非空时拒绝本次调用；模型会收到 `E_PLUGIN_DENIED`，文本含插件名与该原因。 */
      deny?: string;
      /** 替换参数；改写发生在沙盒判定、bash 规则与授权之前。 */
      arguments?: Record<string, unknown>;
    };

/** `afterToolCall` 的事件；返回 `{ content?, structuredContent? }` 可改写结果。 */
export interface AfterToolCallEvent extends BeforeToolCallEvent {
  /** 工具结果的正文。 */
  content: string;
  /** 工具的结构化结果；没有时为 `undefined`。 */
  structuredContent?: unknown;
  /** 工具是否以失败结束。 */
  isError: boolean;
}

/** 代理消息的来源。 */
export interface AgentMessageMeta {
  from_id: string;
  from_title: string;
  /** `"injected"` 或 `"woken"`。 */
  delivery: string;
}

/** 一次模型请求的 token 用量。 */
export interface Usage {
  inputTokens: number;
  outputTokens: number;
  cachedInputTokens: number;
  cacheCreationInputTokens: number;
  reasoningTokens: number;
}

/** 入站消息（用户输入、steer、代理投递共用）。 */
export interface MessageReceivedEvent {
  atMs: number;
  /** `"user" | "steer" | "agent"`。 */
  source: string;
  text: string;
  images: number;
  /** 代理消息的来源信息；用户输入时为 `undefined`。 */
  agent?: AgentMessageMeta;
}

/** 会话开始。 */
export interface SessionStartEvent {
  atMs: number;
  sessionId: string;
  cwd: string;
  model: string;
  mode: string;
  permission: string;
  isSubagent: boolean;
  /** `"user" | "subagent" | "rewind"`。 */
  origin: string;
  parentSessionId?: string;
  title?: string;
}

/** 开始提示。 */
export interface BeforePromptEvent {
  atMs: number;
  promptId: string;
  firstPrompt: boolean;
  model: string;
  mode: string;
  permission: string;
  source: string;
  text: string;
  images: number;
}

/** 提示结束。 */
export interface AfterPromptEvent {
  atMs: number;
  promptId: string;
  finishReason?: string;
  usage: Usage;
  durationMs: number;
  loopDetected: boolean;
  error?: string;
}

/** 会话结束。 */
export interface SessionEndEvent {
  atMs: number;
  reason: "deleted" | "unloaded";
}

/** 引擎 / 自主程度 / 计划态 / 模型 / 权限切换。 */
export interface SessionConfigChangedEvent {
  atMs: number;
  field: "engine" | "autonomy" | "plan_mode" | "model" | "permission";
  from: string;
  to: string;
}

/** 一次上游模型请求尝试。 */
export interface ModelCallEvent {
  atMs: number;
  promptId: string;
  /** 从 1 开始的尝试序号，重试会递增。 */
  attempt: number;
}

export interface BeforeModelCallEvent extends ModelCallEvent {
  provider: string;
  model: string;
  effort?: string;
  messages: number;
  tools: number;
  contextTokens: number;
  maxOutputTokens?: number;
}

export interface AfterModelCallEvent extends ModelCallEvent {
  finishReason?: string;
  usage?: Usage;
  firstTokenMs?: number;
  durationMs: number;
  mismatch: string[];
  error?: string;
}

/** 上下文压缩。 */
export interface CompactionEvent {
  atMs: number;
  reason: "threshold" | "overflow" | "manual" | "pre_approve" | "switch";
}

export interface BeforeCompactionEvent extends CompactionEvent {
  instructions?: string;
  model?: string;
}

export interface AfterCompactionEvent extends CompactionEvent {
  ok: boolean;
  method?: string;
  tokensBefore?: number;
  tokensAfter?: number;
  full?: boolean;
  durationMs: number;
  error?: string;
}

/** 权限询问。 */
export interface PermissionRequestedEvent {
  atMs: number;
  promptId: string;
  requestId: string;
  toolCallId: string;
  toolName: string;
  title: string;
  body?: string;
  /** 本次提供给用户的选项 id。 */
  options: string[];
}

export interface PermissionResolvedEvent {
  atMs: number;
  promptId: string;
  requestId: string;
  /** 用户或插件选中的选项；取消时为 `null`。 */
  option: string | null;
}

export interface PlanDecidedEvent {
  atMs: number;
  planId: string;
  action: "execute" | "execute_compacted" | "execute_new_session" | "reject" | "restore";
}

export interface AgentStartedEvent {
  atMs: number;
  agentId: string;
  parentSessionId: string;
  title: string;
  model: string;
  task: string;
}

export interface AgentFinishedEvent {
  atMs: number;
  agentId: string;
  parentSessionId: string;
  status: string;
  finishReason?: string;
  lastMessage?: string;
}

export interface JobFinishedEvent {
  atMs: number;
  jobId: string;
  command: string;
  exitCode?: number;
  /** 仅非主动停止且非超时的信号终止时有值（规范信号名如 `"SIGTERM"`、`"SIGKILL"`）。 */
  signal?: string;
  logPath: string;
}

export interface UserCommandEvent {
  atMs: number;
  command: string;
  durationMs: number;
  isError: boolean;
  status: string;
  content: string;
}

/**
 * 生命周期钩子。能改变行为的钩子会返回表格中的字段；其余返回值被忽略。
 * 只消费下表中的字段：字段类型不对就忽略并告警，不会停用插件。
 */
export interface Hooks {
  beforeToolCall?(
    event: BeforeToolCallEvent,
    ctx: Session,
  ): BeforeToolCallResult | Promise<BeforeToolCallResult>;
  /** 返回 `{ content?, structuredContent? }`；在归档、落库、回灌模型之前改写。 */
  afterToolCall?(
    event: AfterToolCallEvent,
    ctx: Session,
  ): { content?: string; structuredContent?: unknown } | void | Promise<{ content?: string; structuredContent?: unknown } | void>;
  /** 返回 `{ text? }`；在消息写入 transcript 之前改写正文。 */
  messageReceived?(
    event: MessageReceivedEvent,
    ctx: Session,
  ): { text?: string } | void | Promise<{ text?: string } | void>;
  /** 返回 `{ messages?: { role?: "system" | "user"; text: string }[] }`。 */
  sessionStart?(
    event: SessionStartEvent,
    ctx: Session,
  ): { messages?: { role?: "system" | "user"; text: string }[] } | void | Promise<{ messages?: { role?: "system" | "user"; text: string }[] } | void>;
  /** 返回 `{ option?: string }`，只能是本次提供的一次性选项。 */
  permissionRequested?(
    event: PermissionRequestedEvent,
    ctx: Session,
  ): { option?: string } | void | Promise<{ option?: string } | void>;
  /** 返回 `{ task? }`，在子代理首轮提示之前改写任务。 */
  agentStarted?(
    event: AgentStartedEvent,
    ctx: Session,
  ): { task?: string } | void | Promise<{ task?: string } | void>;
  beforePrompt?(event: BeforePromptEvent, ctx: Session): void | Promise<void>;
  afterPrompt?(event: AfterPromptEvent, ctx: Session): void | Promise<void>;
  sessionEnd?(event: SessionEndEvent, ctx: Session): void | Promise<void>;
  sessionConfigChanged?(event: SessionConfigChangedEvent, ctx: Session): void | Promise<void>;
  beforeModelCall?(event: BeforeModelCallEvent, ctx: Session): void | Promise<void>;
  afterModelCall?(event: AfterModelCallEvent, ctx: Session): void | Promise<void>;
  beforeCompaction?(event: BeforeCompactionEvent, ctx: Session): void | Promise<void>;
  afterCompaction?(event: AfterCompactionEvent, ctx: Session): void | Promise<void>;
  permissionResolved?(event: PermissionResolvedEvent, ctx: Session): void | Promise<void>;
  planDecided?(event: PlanDecidedEvent, ctx: Session): void | Promise<void>;
  agentFinished?(event: AgentFinishedEvent, ctx: Session): void | Promise<void>;
  jobFinished?(event: JobFinishedEvent, ctx: Session): void | Promise<void>;
  userCommand?(event: UserCommandEvent, ctx: Session): void | Promise<void>;
}

/** `export default` 的形状。 */
export interface Plugin {
  /** 可选；与 `plugin.json` 不一致时以清单为准。 */
  name?: string;
  version?: string;
  description?: string;
  /**
   * 模块求值完成后调用一次；宿主会等 Promise 落定，并受 `load_timeout_ms` 约束。
   *
   * 加载发生在会话之外，所以这里没有会话上下文：`session()` 与 `tools.call()`
   * 都会抛错，`log` 可用。
   */
  activate?(): void | Promise<void>;
  /** 进程退出或插件卸载时调用。 */
  deactivate?(): void | Promise<void>;
  /** 工具名 → 定义。名字全局唯一，只允许字母、数字、下划线、连字符。 */
  tools?: Record<string, ToolDefinition>;
  /** 命令名 → 定义，最终是 `/命令名`；与插件名同规则。 */
  commands?: Record<string, CommandDefinition>;
  hooks?: Hooks;
  /**
   * 提示词贡献：返回的文本进系统提示的 `<plugins>` 片段，按插件名排序拼接。
   * 这条片段每轮重建，不要放每次都变的内容。
   */
  prompt?(ctx: Session): string | string[] | undefined | Promise<string | string[] | undefined>;
}
