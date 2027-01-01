// Code generated from moc-protocol/protocol.schema.json; DO NOT EDIT.
// schema sha256: fb42e15a87594d4b
// 重生成：pnpm gen:protocol（Rust 侧先 MOC_UPDATE_SCHEMA=1 cargo test -p moc-protocol）。
// biome-ignore-all lint/complexity/noBannedTypes: 空 params 的 schema 没有字段，json2ts 生成空类型
// biome-ignore-all lint/suspicious/noEmptyInterface: 空 params 的 schema 没有字段，json2ts 生成空接口

/**
 * 子代理的运行状态。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentStatus".
 */
export type AgentStatus =
  | ("queued" | "running" | "completed" | "stopped" | "failed" | "idle")
  | "suspended"
  | "archived";
/**
 * 子代理或会话进入可恢复挂起态的具体原因。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SuspendReasonKind".
 */
export type SuspendReasonKind =
  | "rate_limited"
  | "transient_upstream"
  | "process_hibernate"
  | "user_paused"
  | "waiting_on_children"
  | "crash_interrupted"
  | "escalated";
/**
 * 一次代理间消息投递的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentMessageOutcome".
 */
export type AgentMessageOutcome = "injected" | "woken" | "failed";
/**
 * 子代理工具调用进度事件。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentProgressEvent".
 */
export type AgentProgressEvent = "tool_started" | "tool_finished";
/**
 * 结束原因。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FinishReason".
 */
export type FinishReason =
  | "Stop"
  | "StopSequence"
  | "Length"
  | "ToolCalls"
  | "ContentFilter"
  | "Refusal"
  | "PauseTurn"
  | "Cancelled"
  | "Interrupted"
  | "LoopDetected"
  | "MaxTurns"
  | {
      Other: string;
    };
/**
 * 消息内容块。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ContentPart".
 */
export type ContentPart =
  | {
      Text: string;
    }
  | {
      ResponsePhase: string;
    }
  | {
      Image: {
        /**
         * 精度提示，仅 Chat / Responses 支持。
         */
        detail?: ImageDetail | null;
        /**
         * 图片来源。
         */
        source:
          | {
              Url: string;
            }
          | {
              Base64: {
                /**
                 * 不含 `data:` 前缀的 base64 载荷。
                 */
                data: string;
                /**
                 * MIME 类型，如 `image/png`。
                 */
                media_type: string;
              };
            };
      };
    }
  | {
      Media: Media;
    }
  | {
      Reasoning: ReasoningBlock;
    }
  | {
      ToolCall: ToolCall;
    }
  | {
      ToolResult: ToolResult;
    };
/**
 * 图片精度提示。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ImageDetail".
 */
export type ImageDetail = "auto" | "low" | "high";
/**
 * 思维链块。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ReasoningBlock".
 */
export type ReasoningBlock =
  | {
      Text: {
        /**
         * Anthropic 的签名；其余协议为 `None`。
         */
        signature?: string | null;
        /**
         * 思维链文本。
         */
        text: string;
      };
    }
  | {
      Redacted: {
        /**
         * 上游返回的不透明数据。
         */
        data: string;
      };
    }
  | {
      Item: ReasoningItem;
    }
  | {
      ThoughtSignature: {
        /**
         * 上游返回的不透明签名。
         */
        signature: string;
      };
    };
/**
 * 图片来源。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ImageSource".
 */
export type ImageSource =
  | {
      Url: string;
    }
  | {
      Base64: {
        /**
         * 不含 `data:` 前缀的 base64 载荷。
         */
        data: string;
        /**
         * MIME 类型，如 `image/png`。
         */
        media_type: string;
      };
    };
/**
 * 一段用户输入。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "InputPart".
 */
export type InputPart =
  | {
      /**
       * 正文。
       */
      text: string;
      type: "text";
    }
  | {
      /**
       * 精度提示；`None` 交给上游默认。
       */
      detail?: ImageDetail | null;
      /**
       * 草稿里引用这张图的 `#N`。排队期间其他消息可能先提交，最终编号由会话分配。
       */
      number?: number | null;
      /**
       * 图片来源。
       */
      source:
        | {
            Url: string;
          }
        | {
            Base64: {
              /**
               * 不含 `data:` 前缀的 base64 载荷。
               */
              data: string;
              /**
               * MIME 类型，如 `image/png`。
               */
              media_type: string;
            };
          };
      type: "image";
    }
  | {
      /**
       * 本条消息内的引用名（不含 `#`），正文以 `#<name>` 引用。
       */
      name: string;
      /**
       * core 所在机器上的绝对路径（可用 `~` 开头）。
       */
      path: string;
      type: "file";
    };
/**
 * assistant 增量。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AssistantDelta".
 */
export type AssistantDelta =
  | {
      /**
       * 增量文本。
       */
      delta: string;
      type: "text";
    }
  | {
      /**
       * 增量文本。
       */
      delta: string;
      type: "reasoning";
    }
  | {
      type: "usage";
      usage: Usage;
    };
/**
 * 工具执行终态。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolStatus".
 */
export type ToolStatus = "completed" | "error" | "denied" | "cancelled";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BoostKind".
 */
export type BoostKind = "code" | "investigate";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BoostPhase".
 */
export type BoostPhase = "route" | "work" | "improve" | "verify" | "answer";
/**
 * 浏览器 AI 光标动画状态。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserCursorState".
 */
export type BrowserCursorState =
  | "idle"
  | "browsing"
  | "clicking"
  | "typing"
  | "scrolling"
  | "thinking"
  | "done";
/**
 * AI 滚动方向提示。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserScrollDirection".
 */
export type BrowserScrollDirection = "up" | "down" | "left" | "right";
/**
 * 浏览器候选来源。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserOrigin".
 */
export type BrowserOrigin = ("local" | "windows_host") | "cdp";
/**
 * `browser/control` 支持的操作类型。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserControlAction".
 */
export type BrowserControlAction =
  | "launch"
  | "takeover"
  | "release"
  | "resume_user_pause"
  | "stop_agent"
  | "close"
  | "get_state";
/**
 * 浏览器控制权状态。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserControlMode".
 */
export type BrowserControlMode = "agent" | "human" | "waiting_for_user";
/**
 * 当前页面视觉明暗主题（用于自适应 AI 光标外圈与高对比描边）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserPageTheme".
 */
export type BrowserPageTheme = "light" | "dark";
/**
 * WSL 环境网络模式（非 WSL 平台固定为 `not_wsl`）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserWslMode".
 */
export type BrowserWslMode = "not_wsl" | "mirrored" | "nat";
/**
 * 页面连接安全等级（地址栏锁/告警图标依据）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserSecurityLevel".
 */
export type BrowserSecurityLevel = "secure" | "local" | "insecure" | "error";
/**
 * 浏览器页签归属方。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserTabOwner".
 */
export type BrowserTabOwner = "agent" | "human";
/**
 * 旁路问答单轮状态。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BtwTurnStatus".
 */
export type BtwTurnStatus = "waiting" | "generating" | "done" | "cancelled" | "failed";
/**
 * 旁路生成的一步（经 `SessionUpdate::BtwEvent` 随有序会话事件流推送）。
 *
 * 与 [`super::update::SessionUpdate`] 一样是会增长的枚举：前端遇到不认识的
 * `type` 必须整条丢弃，不能报错或断开连接。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BtwUpdate".
 */
export type BtwUpdate =
  | {
      type: "started";
    }
  | {
      type: "waiting";
    }
  | {
      type: "generating";
    }
  | {
      text: string;
      type: "text_delta";
    }
  | {
      text: string;
      type: "reasoning_delta";
    }
  | {
      result: BtwResult;
      type: "finished";
    }
  | {
      message: string;
      type: "failed";
    };
/**
 * 同一路径可能使用不同的请求结构，不能根据 URL 推断格式。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "DecisionDialect".
 */
export type DecisionDialect =
  | "system_one"
  | "sensenova"
  | "openrouter"
  | "vllm"
  | "openai"
  | "google";
/**
 * 只读转写定位符。子调用必须在指定父调用的范围内查找。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "HistoryViewTarget".
 */
export type HistoryViewTarget =
  | {
      before_id: string;
      count: number;
      cursor?: string | null;
      kind: "turns";
      offset: number;
    }
  | {
      end_offset?: number | null;
      first_id: string;
      kind: "work";
      last_id: string;
      offset: number;
    }
  | {
      kind: "children";
      offset: number;
      parent_tool_call_id: string;
    }
  | {
      id: string;
      kind: "child";
      parent_tool_call_id: string;
    }
  | {
      id: string;
      kind: "entry";
    }
  | {
      id: string;
      kind: "entry_diff";
    }
  | {
      id: string;
      kind: "child_diff";
      parent_tool_call_id: string;
    };
/**
 * 命令（或子命令）的执行语义分类：前后端补全、禁态提示与服务端并发/互斥治理共用同一词表。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "CommandExecutionKind".
 */
export type CommandExecutionKind =
  | "read_only"
  | "runtime_control"
  | "config_mutation"
  | "main_operation"
  | "side_channel";
/**
 * 会话级编排/模式冲突标签：声明命令或子动作在何种活跃会话状态下不可触发。
 *
 * 前端据此在菜单中置灰原因并在执行前预检，Core 的 `control` 裁决器执行权威强校验，
 * 避免新增模式或命令时出现前后端门控漂移。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionConflictTag".
 */
export type SessionConflictTag =
  | "swarm_active"
  | "swarm_member"
  | "swarm_stale"
  | "plan_active"
  | "goal_active"
  | "goal_unfinished"
  | "fusion_pending"
  | "engine_locked";
/**
 * 会话级正向状态前提标签：声明命令或子动作必须在何种会话条件成立时才可触发。
 *
 * 与 [`SessionConflictTag`] 成对表达完整的状态门控矩阵：
 * 冲突表达「什么状态挡住了它」，前提表达「缺少什么状态使它没有操作对象」。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionRequirementTag".
 */
export type SessionRequirementTag =
  | "session"
  | "swarm_active"
  | "swarm_present"
  | "goal_exists"
  | "goal_editable"
  | "goal_active"
  | "goal_resumable"
  | "plan_active"
  | "plan_present"
  | "grill_active"
  | "active_work";
/**
 * 运行时动态参数来源：前端从已有状态实时供给候选与状态标记。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "DynamicSource".
 */
export type DynamicSource = "sandbox_mode" | "mcp_server" | "model";
/**
 * 参数填写形态：驱动前端的二级菜单、参数补全、命令胶囊收拢与输入引导。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ParamKind".
 */
export type ParamKind = "text" | "path" | "choice" | "dynamic" | "number" | "token";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ConfigAction".
 */
export type ConfigAction =
  | {
      action: "read";
      cwd: string;
      scope: ConfigScope;
    }
  | {
      action: "save";
      cwd: string;
      document: unknown;
      revision: string;
      scope: ConfigScope;
    }
  | {
      action: "models";
      id: string;
      provider: unknown;
    }
  | {
      action: "test_provider";
      id: string;
      provider: unknown;
    }
  | {
      action: "test_decision";
      cwd: string;
      model_id: string;
      provider_id: string;
      sample: DecisionSample;
    }
  | {
      action: "executable_choices";
      kind: ExecutableKind;
      refresh: boolean;
    }
  | {
      action: "test_shell";
      shell: string;
    }
  | {
      action: "select_model";
      cwd: string;
      selector: string;
    }
  | {
      action: "pin_model";
      model_id: string;
      pinned: boolean;
    }
  | {
      action: "pricing_status";
    }
  | {
      action: "refresh_pricing";
      source?: string | null;
    }
  | {
      action: "pricing_suggest";
      model_id: string;
      query?: string | null;
    }
  | {
      action: "set_pricing_alias";
      model_id: string;
      target?: string | null;
    }
  | {
      action: "maintenance";
      apply: boolean;
    }
  | {
      action: "session_storage";
    }
  | {
      action: "clean_storage";
      tokens: string[];
    }
  | {
      action: "protect_storage";
      protected: boolean;
      session_id: string;
    };
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ConfigScope".
 */
export type ConfigScope = "global" | "project";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "DecisionSample".
 */
export type DecisionSample = "text" | "image";
/**
 * 只在编辑可执行文件时查询宿主机，配置文档不包含探测结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ExecutableKind".
 */
export type ExecutableKind = "shell" | "browser";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FieldKind".
 */
export type FieldKind =
  | {
      type: "bool";
    }
  | {
      type: "integer";
    }
  | {
      type: "number";
    }
  | {
      type: "text";
    }
  | {
      type: "secret";
    }
  | {
      type: "multiline";
    }
  | {
      type: "strings";
    }
  | {
      type: "object";
    }
  | {
      type: "optional_bool";
    }
  | {
      type: "signed_integer";
    }
  | {
      type: "signed_number";
    }
  | {
      type: "json";
    }
  | {
      options: ChoiceOption[];
      type: "choice";
    };
/**
 * 模型定价来源。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PricingOrigin".
 */
export type PricingOrigin =
  | {
      kind: "manual";
    }
  | {
      kind: "auto";
      /**
       * 在该源中匹配到的模型标识。
       */
      matched_id: string;
      /**
       * 命中的价格源标识（如 `models.dev`、`litellm`、`openrouter` 或自定义 URL）。
       */
      source: string;
    };
/**
 * 模型接受的输入模态。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ModelInput".
 */
export type ModelInput = "text" | "image" | "audio" | "video";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ConfigReply".
 */
export type ConfigReply =
  | {
      data: SettingsDocument;
      kind: "settings";
    }
  | {
      data: CatalogModel[];
      kind: "models";
    }
  | {
      data: ProviderTestResult;
      kind: "provider_test";
    }
  | {
      data: DecisionTestResult;
      kind: "decision_test";
    }
  | {
      data: ChoiceOption[];
      kind: "executable_choices";
    }
  | {
      data: ShellTestResult;
      kind: "shell_test";
    }
  | {
      data: MaintenanceReport;
      kind: "maintenance";
    }
  | {
      data: PricingCatalogStatus;
      kind: "pricing_status";
    }
  | {
      data: PricingCandidate[];
      kind: "pricing_suggestions";
    }
  | {
      data: string;
      kind: "updated";
    };
/**
 * 保留上游置信度；它不一定等于最高概率，不能在不同模型之间直接比较。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "DecisionAnswer".
 */
export type DecisionAnswer =
  | {
      confidence?: number | null;
      probability: number;
      type: "predicate";
    }
  | {
      choice: string;
      confidence?: number | null;
      probabilities: {
        [k: string]: number;
      };
      type: "choice";
    }
  | {
      confidence?: number | null;
      /**
       * 下标与请求中的 levels 一致。
       */
      probabilities: number[];
      score: number;
      type: "score";
    }
  | {
      type: "refusal";
    };
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "StorageKind".
 */
export type StorageKind = "outputs" | "logs" | "downloads" | "staging";
/**
 * [`DiffLine`] 的类别。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "DiffLineKind".
 */
export type DiffLineKind = "equal" | "delete" | "insert";
/**
 * 提示失败的根因类别。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FailureCategory".
 */
export type FailureCategory =
  | "transport"
  | "api"
  | "stream"
  | "decode"
  | "encode"
  | "capacity"
  | "persistent"
  | "guard"
  | "validation"
  | "session"
  | "io"
  | "protocol"
  | "tool"
  | "unknown";
/**
 * 提示失败所处的执行阶段。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FailurePhase".
 */
export type FailurePhase =
  | "preparation"
  | "request"
  | "stream"
  | "compaction"
  | "tool_dispatch"
  | "local"
  | "unknown";
/**
 * 目录项类型。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsEntryKind".
 */
export type FsEntryKind = "dir" | "file";
/**
 * 文件内容编码判定。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsFileEncoding".
 */
export type FsFileEncoding = "utf8" | "binary";
/**
 * 仓库正在进行中的多步 Git 操作。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "GitOperation".
 */
export type GitOperation = "merge" | "rebase" | "cherry_pick" | "revert" | "bisect";
/**
 * 切换分支被硬阻断的原因分类。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "GitSwitchBlockReason".
 */
export type GitSwitchBlockReason =
  | "not_a_repo"
  | "busy_sessions"
  | "operation_in_progress"
  | "unresolved_conflicts"
  | "worktree_in_use"
  | "invalid_branch_name"
  | "branch_exists"
  | "branch_not_found"
  | "unborn_repo"
  | "lock_file"
  | "git_failed";
/**
 * 脏工作区切换策略。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "GitSwitchDirtyPolicy".
 */
export type GitSwitchDirtyPolicy = "check" | "stash" | "carry";
/**
 * `session/goal` 的动作。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "GoalAction".
 */
export type GoalAction =
  | {
      action: "show";
    }
  | {
      action: "create";
      objective: string;
    }
  | {
      action: "edit";
      objective: string;
    }
  | {
      action: "pause";
    }
  | {
      action: "resume";
    }
  | {
      action: "clear";
    };
/**
 * 目标的生命周期相位。armed/disarmed 是进程内属性，不在此列。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "GoalPhase".
 */
export type GoalPhase = "active" | "paused" | "blocked" | "complete";
/**
 * Plan 模式下的 Grill 访谈强度。
 *
 * 仅在 `plan_active == true` 时允许非 `Off`；退出或批准 Plan 时自动归零。
 * 切换回 `Off` 回归普通 Plan 默认要求（阻塞性歧义或重大影响决策仍应先用 `ask` 确认）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "GrillIntensity".
 */
export type GrillIntensity = "off" | "quick" | "balanced" | "deep";
/**
 * 历史重写原因；在线观察者收到 `HistoryReset` 后按需重同步快照。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "HistoryResetReason".
 */
export type HistoryResetReason = "rewind" | "redo" | "reask" | "compacted";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "HistoryView".
 */
export type HistoryView =
  | {
      chat: ChatHistoryPreview;
      entries: TranscriptEntry[];
      kind: "turns";
      next_cursor?: string | null;
    }
  | {
      chat: ChatHistoryPreview;
      entries: TranscriptEntry[];
      kind: "work";
      next_offset?: number | null;
    }
  | {
      items: HistoryChildPreview[];
      kind: "children";
      next_offset?: number | null;
    }
  | {
      call: TranscriptChildCall1;
      kind: "child";
    }
  | {
      entry: TranscriptEntry;
      kind: "entry";
    }
  | {
      diff?: ToolDiff | null;
      kind: "diff";
    };
/**
 * 任务生命周期：monitored 会自然结束并回报；persistent 是常驻服务，只能被终止。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "JobLifecycle".
 */
export type JobLifecycle = "monitored" | "persistent";
/**
 * 任务从哪条路径进入（或尚未进入）后台。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "JobOrigin".
 */
export type JobOrigin = "foreground" | "explicit" | "auto_background" | "user_background";
/**
 * 任务运行状态。`exited` 时退出码见 [`JobInfo::exit_code`]。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "JobStatus".
 */
export type JobStatus = ("running" | "exited" | "killed" | "timed_out") | "killing";
/**
 * 蜂群调度器唤醒成员的投递类别。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmWakeKind".
 */
export type SwarmWakeKind = "board" | "brief" | "task";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "StartupTipAction".
 */
export type StartupTipAction = "install_git_bash" | "open_shell_settings";
/**
 * 正常作答的结构化答案载荷。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "InteractionAnswer".
 */
export type InteractionAnswer =
  | {
      kind: "ask";
      result: AskResult;
    }
  | {
      kind: "permission";
      result: PermissionResult;
    };
/**
 * Core 持有的待处理交互载荷。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "InteractionPayload".
 */
export type InteractionPayload =
  | {
      kind: "ask";
      params: AskParams;
    }
  | {
      kind: "permission";
      params: PermissionRequestParams;
    };
/**
 * 范围高亮的宿主文本位置。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PermissionSpanTarget".
 */
export type PermissionSpanTarget = "command" | "path";
/**
 * 交互结算形态：区分正常作答、用户跳过/取消与前端能力不支持。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "InteractionResolution".
 */
export type InteractionResolution =
  | {
      answer: InteractionAnswer;
      status: "answered";
    }
  | {
      status: "dismissed";
    }
  | {
      status: "cancelled";
    }
  | {
      reason?: string | null;
      status: "unavailable";
    };
/**
 * Todo 任务状态。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TodoStatus".
 */
export type TodoStatus = "pending" | "in_progress" | "completed" | "blocked" | "abandoned";
/**
 * 尚未落库的运行中工具调用状态。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "LiveToolStatus".
 */
export type LiveToolStatus = "previewing" | "running";
/**
 * Core 托管的长操作类型。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "OperationKind".
 */
export type OperationKind =
  | "prompt"
  | "retry"
  | "bash"
  | "compact"
  | "reask"
  | "plan_approve"
  | "btw"
  | "skills_compact"
  | "plugin_command";
/**
 * Core 托管操作的当前阶段。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "OperationPhase".
 */
export type OperationPhase =
  | "queued"
  | "running"
  | "waiting_interaction"
  | "compacting"
  | "completed"
  | "cancelled"
  | "failed";
/**
 * 供应商调度门禁排队原因。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ProviderWaitKind".
 */
export type ProviderWaitKind = "cooldown" | "concurrency" | "probing";
/**
 * 单个 MCP server 的连接阶段。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "McpServerPhase".
 */
export type McpServerPhase = "connecting" | "connected" | "reconnecting" | "failed" | "disabled";
/**
 * 选项语义分类。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PermissionOptionKind".
 */
export type PermissionOptionKind = "allow_once" | "allow_session" | "reject_once";
/**
 * 用户对计划的处理动作。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanAction".
 */
export type PlanAction = "execute" | "execute_compacted" | "execute_new_session";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanStrategy".
 */
export type PlanStrategy = "normal" | "boost" | "swarm" | "turbo";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanCheckScope".
 */
export type PlanCheckScope = "fact" | "implementation";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanCheckStatus".
 */
export type PlanCheckStatus = "pending" | "verified" | "dismissed" | "acceptance" | "needs_input";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanItemStatus".
 */
export type PlanItemStatus = "pending" | "passed" | "failed" | "blocked";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanDisposition".
 */
export type PlanDisposition = "open" | "resolved" | "dismissed" | "suggested";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanEvidenceKind".
 */
export type PlanEvidenceKind = "source" | "probe" | "change" | "external";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanSeverity".
 */
export type PlanSeverity = "P0" | "P1" | "P2" | "P3";
/**
 * 计划生命周期状态。
 *
 * 一次计划审阅的典型轨迹：`plan` 反复起草/修订（`draft`）→ `exit_plan`
 * 提交（`submitted`）→ 用户提交批注（`revised`）→ 模型写出新版后旧版
 * （`superseded`）。退出计划模式后未执行的计划归档，仍可手动批准。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanStatus".
 */
export type PlanStatus = "approved" | "draft" | "submitted" | "revised" | "superseded" | "archived";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanReviewRecovery".
 */
export type PlanReviewRecovery = "legacy_limitations" | "from_child" | "unavailable";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanReviewPhase".
 */
export type PlanReviewPhase =
  | "reviewing"
  | "revising"
  | "verifying"
  | "arbitrating"
  | "checking_impossibility"
  | "needs_input"
  | "passed"
  | "impossible"
  | "cancelled"
  | "failed"
  | "suspended";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanRunStatus".
 */
export type PlanRunStatus =
  | "starting"
  | "running"
  | "verifying"
  | "paused"
  | "completed"
  | "cancelled";
/**
 * 单次提示的执行模式：仅约束该次 `session/prompt`，提示结束即失效。
 *
 * 模式与 [`super::session::SessionEngine`] 引擎正交：引擎在会话级锁定，
 * 模式仅收紧该次提示的工具权限，不写入会话日志，也不推送变更事件。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PromptMode".
 */
export type PromptMode = "ask";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "QueueAction".
 */
export type QueueAction =
  | {
      prompt: QueuePrompt;
      target_operation_id: string;
      type: "enqueue";
    }
  | {
      command: BashCommand;
      target_operation_id: string;
      type: "shell";
    }
  | {
      item_id: string;
      type: "remove";
    }
  | {
      before?: string | null;
      item_id: string;
      type: "move";
    }
  | {
      item_id: string;
      target_operation_id?: string | null;
      type: "send_now";
    }
  | {
      prompt: QueuePrompt;
      target_operation_id: string;
      type: "interrupt";
    };
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "QueueChange".
 */
export type QueueChange = "enqueue" | "shell" | "remove" | "move" | "send_now" | "interrupt";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "QueueCommand".
 */
export type QueueCommand =
  | {
      type: "list";
    }
  | {
      item_id: string;
      type: "get";
    }
  | {
      request_id: string;
      type: "receipt";
    }
  | {
      action: QueueAction;
      expected_version: number;
      request_id: string;
      type: "write";
    };
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "QueuePause".
 */
export type QueuePause =
  | "interrupted"
  | "failed"
  | "unverified"
  | "review"
  | "impossible"
  | "missing_shell"
  | "invalid_input"
  | "storage";
/**
 * 消息角色。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "Role".
 */
export type Role = "System" | "Developer" | "User" | "Assistant" | "Tool" | "Custom";
/**
 * 会话命令执行权限。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPermission".
 */
export type SessionPermission = ("full" | "workspace") | "yolo" | "workspace_only";
/**
 * 会话运行态的细分子阶段。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionActivityKind".
 */
export type SessionActivityKind = "working" | "retrying" | "rate_limited" | "queued" | "compacting";
/**
 * `session/attach` 的访问模式。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionAttachMode".
 */
export type SessionAttachMode = "control" | "observe";
/**
 * 冻结快照传输封装：小快照直接内联，大快照复用 `session/history` 的 `read`/`close` 分块读取。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionAttachSnapshotPayload".
 */
export type SessionAttachSnapshotPayload =
  | {
      snapshot: SessionSnapshot;
      type: "inline";
    }
  | {
      data: string;
      next_offset?: number | null;
      offset: number;
      transfer_id: string;
      type: "chunk";
    };
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SkillsCompactAction".
 */
export type SkillsCompactAction = "missing" | "force" | "cleanup" | "clear";
/**
 * 全局技能摘要压缩阶段。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SkillsCompactStatePhase".
 */
export type SkillsCompactStatePhase =
  | "preparing"
  | "generating"
  | "committing"
  | "cleaning"
  | "done"
  | "cancelled"
  | "failed";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmPhase".
 */
export type SwarmPhase = "planning" | "pending" | "running" | "complete" | "off";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TurboStatus".
 */
export type TurboStatus =
  | "queued"
  | "working"
  | "ready"
  | "testing"
  | "passed"
  | "failed"
  | "cancelled"
  | "selected";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TurboPhase".
 */
export type TurboPhase =
  | "planning"
  | "running"
  | "choosing"
  | "integrating"
  | "paused"
  | "delivered"
  | "abandoned";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TurboSelection".
 */
export type TurboSelection = "best" | "first_verified" | "manual";
/**
 * 会话自主程度：哪些确认由系统代答而不打扰用户。
 *
 * 档位从低到高单向收紧人工介入；`session/set_autonomy` 随时可改，随会话持久化。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionAutonomy".
 */
export type SessionAutonomy = "default" | "dont_ask" | "unattended";
/**
 * 会话引擎：模型与工具的交互形态。
 *
 * 引擎是会话级属性：`session/new` 或空白期（没有任何用户提示）的
 * `session/set_engine` 决定一次会话的引擎；会话跑过第一条用户提示后
 * [`SessionInfo::engine_locked`] 为真，引擎不能再改。
 *
 * plan 与 ask 不是引擎：plan 是叠加在任意引擎上的持久模式
 * （[`SessionInfo::plan_active`]，`session/plan_mode` 进出），ask 是
 * [`super::prompt::PromptParams::mode`] 声明的单次提示只读模式。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionEngine".
 */
export type SessionEngine = "standard" | "ptc" | "clm_experimental";
/**
 * 块偏移以冻结 JSON 的 UTF-8 字节计；同一偏移可重读，直到 close 或过期。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionHistoryParams".
 */
export type SessionHistoryParams =
  | {
      action: "open";
      page: SessionLoadPageParams;
    }
  | {
      action: "view";
      session_id: string;
      target: HistoryViewTarget;
    }
  | {
      action: "read";
      /**
       * 本次期望读取的最大字节数；省略时使用服务端默认块大小，过大或过小由服务端钳制。
       */
      max_bytes?: number | null;
      offset: number;
      transfer_id: string;
    }
  | {
      action: "close";
      transfer_id: string;
    };
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionHistoryResult".
 */
export type SessionHistoryResult =
  | {
      page: SessionLoadPageResult;
      type: "page";
    }
  | {
      payload: HistoryView;
      type: "view";
    }
  | {
      data: string;
      next_offset?: number | null;
      offset: number;
      transfer_id: string;
      type: "chunk";
    }
  | {
      type: "closed";
    };
/**
 * 会话日志文件的磁盘状态。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionLogState".
 */
export type SessionLogState = "present" | "not_written" | "not_file" | "unreadable";
/**
 * 会话简要运行态（供侧栏感知未打开会话）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionRunState".
 */
export type SessionRunState = "idle" | "running" | "waiting_interaction" | "deleted";
/**
 * 会话当前阻塞等待人工处理的具体类别（优先级：`Permission > Browser > Ask > Plan`）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionWaitingKind".
 */
export type SessionWaitingKind = "permission" | "browser" | "ask" | "plan";
/**
 * 目标模型容不下当前上下文时 [`SessionSetModel`] 执行的动作。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionModelOverflowAction".
 */
export type SessionModelOverflowAction = "switch" | "compact" | "ask";
/**
 * 一条会话更新。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionUpdate".
 */
export type SessionUpdate =
  | {
      summary: SwarmSummary;
      type: "swarm_changed";
    }
  | {
      activity?: string | null;
      member: string;
      swarm_id: string;
      type: "swarm_activity_changed";
    }
  | {
      at_ms: number;
      body: string;
      entry_id: string;
      meta: SwarmWakeMeta;
      type: "swarm_wake";
    }
  | {
      agent: AgentInfo;
      type: "agent_started";
    }
  | {
      agent_id: string;
      auto_recovering?: boolean;
      last_message?: string | null;
      retry_at_ms?: number | null;
      status: AgentStatus;
      suspend_reason?: SuspendReasonKind | null;
      type: "agent_status_changed";
    }
  | {
      /**
       * 消息正文。
       */
      body: string;
      meta: AgentMessageMeta1;
      type: "agent_message";
    }
  | {
      at_ms: number;
      body: string;
      entry_id: string;
      meta: AgentResultMeta;
      type: "agent_result";
    }
  | {
      agent_id?: string | null;
      prompt_id: string;
      type: "fusion_wait";
    }
  | {
      pending: boolean;
      type: "fusion_pending_changed";
    }
  | {
      /**
       * 提示 ID。
       */
      prompt_id: string;
      /**
       * 进度行。
       */
      rows: ToolProgressRow[];
      /**
       * 调用 ID，与 [`SessionUpdate::ToolFinished`] 配对。
       */
      tool_call_id: string;
      type: "tool_progress";
    }
  | {
      /**
       * 批次 ID。
       */
      batch_id: string;
      /**
       * 批次内的调用，保持模型返回顺序。
       */
      calls: ToolBatchCall[];
      /**
       * 提示 ID。
       */
      prompt_id: string;
      type: "tool_batch_started";
    }
  | {
      /**
       * 开始时间的 UNIX 毫秒时间戳。
       */
      at_ms: number;
      /**
       * 实际使用的模型 ID。
       */
      model: string;
      /**
       * prompt ID。
       */
      prompt_id: string;
      type: "prompt_started";
      /**
       * 该次提示写入的用户消息 entry ID；retry、后台唤醒或非用户消息为 `None`。
       */
      user_entry_id?: string | null;
    }
  | {
      /**
       * 正文或思考块的稳定展示 ID，跨增量、运行态快照与最终响应保持一致。
       */
      block_id?: string | null;
      /**
       * assistant 增量。
       */
      delta:
        | {
            /**
             * 增量文本。
             */
            delta: string;
            type: "text";
          }
        | {
            /**
             * 增量文本。
             */
            delta: string;
            type: "reasoning";
          }
        | {
            type: "usage";
            usage: Usage;
          };
      /**
       * prompt ID。
       */
      prompt_id: string;
      type: "assistant_delta";
    }
  | {
      name?: string | null;
      preview: ToolPreviewContent;
      preview_id: string;
      prompt_id: string;
      tool_call_id?: string | null;
      type: "tool_preview";
    }
  | {
      calls: ToolPreviewResolution[];
      prompt_id: string;
      type: "tool_previews_resolved";
    }
  | {
      prompt_id: string;
      servers: string[];
      type: "mcp_connecting";
    }
  | {
      prompt_id: string;
      type: "provider_waiting";
      wait?: LiveProviderWait | null;
    }
  | {
      prompt_id: string;
      type: "generation_started";
    }
  | {
      prompt_id: string;
      type: "generation_discarded";
    }
  | {
      /**
       * 即将执行的尝试序号（含首次）；缺省表示旧 core 未提供。
       */
      attempt?: number | null;
      /**
       * 本次重试预算允许的最大尝试次数。
       */
      max_attempts?: number | null;
      message: string;
      prompt_id: string;
      /**
       * 单行精简失败原因（不含倒计时与多行诊断）。
       */
      reason?: string | null;
      /**
       * 距下次重试的等待毫秒数；缺省视为 0（旧 core 未提供时立即倒数到零）。
       */
      retry_in_ms?: number;
      type: "generation_retry";
    }
  | {
      command: BashCommand;
      tool_call_id: string;
      type: "bash_started";
    }
  | {
      /**
       * 参数 JSON 原文：core 实际执行的那一份，前端直接展示。
       */
      arguments: string;
      /**
       * 工具名。
       */
      name: string;
      /**
       * 父调用 ID；`Some` 表示这是 `execute` 沙盒里发起、以该调用为父的嵌套调用。
       */
      parent_tool_call_id?: string | null;
      /**
       * prompt ID。
       */
      prompt_id: string;
      /**
       * 调用 ID，与后续 [`SessionUpdate::ToolFinished`] 配对。
       */
      tool_call_id: string;
      type: "tool_started";
    }
  | {
      approval?: ApprovalSummary | null;
      /**
       * 参数 JSON 原文；与 [`SessionUpdate::ToolStarted`] 同源，供前端补建缺席的调用块。
       */
      arguments: string;
      /**
       * 文件变更的结构化 diff；仅 `edit` / `write` 成功时由 core 给出，
       * 授权弹窗与 transcript 的 diff 渲染都以此为准。
       */
      diff?: ToolDiff | null;
      /**
       * 界面展示用的结果原文（保留终端着色等控制序列）；`None` 表示与 `result` 相同。
       */
      display?: string | null;
      /**
       * 执行耗时毫秒；`None` 表示不计时。
       */
      duration_ms?: number | null;
      /**
       * 工具名；与 [`SessionUpdate::ToolStarted`] 同源，前端补建缺席的调用块时据此命名。
       */
      name: string;
      /**
       * 父调用 ID；与 [`SessionUpdate::ToolStarted`] 同源。
       */
      parent_tool_call_id?: string | null;
      /**
       * prompt ID。
       */
      prompt_id: string;
      result: ToolResult1;
      /**
       * 工具执行终态。
       */
      status: "completed" | "error" | "denied" | "cancelled";
      /**
       * 调用 ID。
       */
      tool_call_id: string;
      type: "tool_finished";
    }
  | {
      /**
       * prompt ID。
       */
      prompt_id: string;
      /**
       * 授权请求 ID。
       */
      request_id: string;
      /**
       * 相关调用 ID。
       */
      tool_call_id: string;
      type: "permission_requested";
    }
  | {
      /**
       * 前端选中的选项；`None` 表示前端没给选择（未注册处理器、选项非法、连接中断），core 按拒绝处理。
       */
      option_id?: string | null;
      /**
       * prompt ID。
       */
      prompt_id: string;
      /**
       * 授权请求 ID。
       */
      request_id: string;
      type: "permission_resolved";
    }
  | {
      /**
       * 结束原因。
       */
      finish_reason:
        | "Stop"
        | "StopSequence"
        | "Length"
        | "ToolCalls"
        | "ContentFilter"
        | "Refusal"
        | "PauseTurn"
        | "Cancelled"
        | "Interrupted"
        | "LoopDetected"
        | "MaxTurns"
        | {
            Other: string;
          };
      message: Message3;
      /**
       * prompt ID。
       */
      prompt_id: string;
      type: "prompt_finished";
      usage: Usage3;
    }
  | {
      message: string;
      prompt_id: string;
      terminal: boolean;
      /**
       * 瞬态过程提醒（如等待首字节超时）；一旦开始输出、重试或结束应由前端自动移除。
       */
      transient?: boolean;
      type: "guard_notice";
    }
  | {
      /**
       * 稳定错误码（`E_PLUGIN_*`）。
       */
      code: string;
      /**
       * 失败原因。
       */
      message: string;
      /**
       * 插件名。
       */
      plugin: string;
      type: "plugin_notice";
    }
  | {
      /**
       * 新标题。
       */
      title: string;
      type: "title_changed";
    }
  | {
      /**
       * 新的锁投影；`None` 表示锁已释放。
       */
      lock?: SessionLockInfo | null;
      type: "lock_changed";
    }
  | {
      permission: SessionPermission;
      type: "permission_changed";
    }
  | {
      engine: SessionEngine;
      type: "engine_changed";
    }
  | {
      autonomy: SessionAutonomy;
      type: "autonomy_changed";
    }
  | {
      active: boolean;
      type: "plan_mode_changed";
    }
  | {
      intensity: GrillIntensity;
      type: "grill_changed";
    }
  | {
      decisions: GrillDecision[];
      type: "grill_decisions_updated";
    }
  | {
      model: string;
      type: "model_changed";
    }
  | {
      enabled: boolean;
      type: "fast_mode_changed";
    }
  | {
      /**
       * 变更后的当前目标投影。
       */
      goal?: GoalView | null;
      type: "goal_changed";
    }
  | {
      boost?: BoostSummary | null;
      type: "boost_changed";
    }
  | {
      turbo: TurboSummary;
      type: "turbo_changed";
    }
  | {
      /**
       * 写入会话的正文。
       */
      body: string;
      meta: GoalRoundMeta1;
      type: "goal_round_message";
    }
  | {
      phases: TodoPhase[];
      type: "todo_changed";
    }
  | {
      /**
       * 仍未完成的待办数。
       */
      open_items: number;
      /**
       * prompt ID。
       */
      prompt_id: string;
      type: "todo_reminder";
    }
  | {
      plan: PlanInfo;
      type: "plan_submitted";
    }
  | {
      plan: PlanInfo;
      type: "plan_updated";
    }
  | {
      review: PlanReviewSummary;
      type: "plan_review_updated";
    }
  | {
      conclusion: PlanImpossible;
      type: "plan_impossible";
    }
  | {
      type: "context_compaction_started";
    }
  | {
      duration_ms?: number | null;
      /**
       * 与历史投影同一条 checkpoint 的 ID，用于快照和实时事件去重。
       */
      entry_id?: string | null;
      /**
       * 本次是否由模型重新生成了摘要；`false` 表示只裁剪了历史（`shake`）。
       */
      full: boolean;
      method: string;
      /**
       * 本次摘要使用的模型选择器；纯本地裁剪或旧服务端省略。
       */
      model?: string | null;
      /**
       * 逐阶段 token 变化；旧服务端与无操作的压缩省略。
       */
      stages?: CompactStage[];
      tokens_after: number;
      tokens_before: number;
      type: "context_compacted";
    }
  | {
      /**
       * 失败原因。
       */
      message: string;
      type: "context_compaction_failed";
    }
  | {
      job: JobInfo;
      type: "job_started";
    }
  | {
      job: JobInfo;
      type: "job_updated";
    }
  | {
      job_id: string;
      /**
       * 最后几行输出（整段替换，不是增量）。
       */
      tail: string;
      tool_call_id: string;
      type: "job_output";
    }
  | {
      job: JobInfo;
      type: "job_finished";
    }
  | {
      /**
       * 写入时间的 UNIX 毫秒时间戳。
       */
      at_ms: number;
      /**
       * 通知原文（含 `<system-reminder>` 外壳）。
       */
      body: string;
      /**
       * 对应 transcript entry ID。
       */
      entry_id: string;
      job: JobInfo1;
      type: "job_notified";
    }
  | {
      deadline: string;
      /**
       * Codex 在客户端计时，不代表上游已确认托管时钟。
       */
      local?: boolean;
      prompt_id: string;
      type: "persistent_deadline";
    }
  | {
      /**
       * 每一处不一致；至少一项（空列表没有任何意义，core 不会发送）。
       */
      fields: UpstreamFieldMismatch[];
      /**
       * prompt ID。
       */
      prompt_id: string;
      type: "upstream_mismatch";
    }
  | {
      /**
       * 写入时间的 UNIX 毫秒时间戳。
       */
      at_ms: number;
      /**
       * 对应的会话日志条目 ID。
       */
      entry_id: string;
      notice: DegradationNoticeInfo1;
      type: "degradation_notice";
    }
  | {
      type: "degradation_dismissed";
      wave_id: string;
    }
  | {
      /**
       * 已写入会话的用户消息 entry ID；缺失时为 `None`。
       */
      entry_id?: string | null;
      /**
       * core 分配的 steering ID。
       */
      id: number;
      /**
       * 已写入会话的正文文本；图片消息可能为空。
       */
      text: string;
      type: "steering_applied";
    }
  | {
      message: string;
      prompt_id: string;
      retryable: boolean;
      type: "error";
    }
  | {
      replayed_tools: boolean;
      type: "prompt_rewound";
    }
  | {
      state: BrowserStateSnapshot;
      type: "browser_state_changed";
    }
  | {
      hint: BrowserActionHint;
      type: "browser_action_hint";
    }
  | {
      kind: OperationKind;
      operation_id: string;
      prompt_id?: string | null;
      started_at_ms: number;
      type: "operation_started";
    }
  | {
      outcome: OperationOutcomeSummary;
      type: "operation_finished";
    }
  | {
      operation_id?: string | null;
      type: "main_slot_changed";
    }
  | {
      queue: QueueSnapshot;
      type: "queue_changed";
    }
  | {
      entry: TranscriptEntry;
      type: "user_message_committed";
    }
  | {
      entry: TranscriptEntry;
      prompt_id: string;
      type: "assistant_response_committed";
    }
  | {
      reason: HistoryResetReason;
      type: "history_reset";
    }
  | {
      interaction: PendingInteraction;
      type: "interaction_requested";
    }
  | {
      interaction_id: string;
      operation_id: string;
      resolution: InteractionResolution;
      source_session_id: string;
      type: "interaction_resolved";
    }
  | {
      operation_id: string;
      question?: string | null;
      request_id: number;
      type: "btw_event";
      update: BtwUpdate;
    }
  | {
      detail?: string | null;
      done?: boolean;
      error?: string | null;
      phase: string;
      type: "worktree_prepare_progress";
    }
  | {
      cwd: string;
      type: "worktree_changed";
      worktree?: SessionWorktreeMeta | null;
    }
  | {
      type: "session_unloaded";
    };
/**
 * 会话所关联受管工作树的生命周期状态。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionWorktreeStatus".
 */
export type SessionWorktreeStatus =
  | "active"
  | "preparing"
  | "prepare_failed"
  | "cleaned"
  | "detached_main";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ShellCheckStatus".
 */
export type ShellCheckStatus = "ready" | "incompatible_msys" | "incompatible" | "failed";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmAction".
 */
export type SwarmAction =
  | {
      type: "approve";
    }
  | {
      feedback: string;
      type: "revise";
    }
  | {
      type: "cancel";
    }
  | {
      type: "off";
    }
  | {
      model: string;
      name: string;
      type: "model";
    }
  | {
      model?: string | null;
      names: string[];
      resume: boolean;
      type: "batch";
    }
  | {
      names: string[];
      type: "batch_pause";
    }
  | {
      names: string[];
      type: "batch_kill";
    }
  | {
      kind: SwarmKind;
      model: string;
      type: "kind_model";
    }
  | {
      accept: boolean;
      name: string;
      type: "decide_model";
    }
  | {
      name: string;
      type: "kill";
    };
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmKind".
 */
export type SwarmKind =
  | "explore"
  | "execute"
  | "review"
  | "verify"
  | "docs"
  | "browser"
  | "monitor";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmStatus".
 */
export type SwarmStatus = "working" | "waiting" | "stopped" | "killed";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmCleanupAction".
 */
export type SwarmCleanupAction = "preview" | "confirm" | "recheck" | "keep" | "unkeep";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TurboAction".
 */
export type TurboAction =
  | {
      candidate: string;
      kind: "choose";
    }
  | {
      kind: "abandon";
    };
/**
 * 可能被上游静默改写的请求字段。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "UpstreamField".
 */
export type UpstreamField = "model" | "effort";
/**
 * 用量来源：会话自身、Fusion sidekick 子会话，或普通子代理（含其后代）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "UsageSource".
 */
export type UsageSource = "session" | "sidekick" | "subagent";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebChatWidth".
 */
export type WebChatWidth = "standard" | "wide" | "full";
/**
 * 上下文占用指示器样式：均只占一个圆环位置（`percent` 额外跟随百分比）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebContextIndicator".
 */
export type WebContextIndicator = "classic" | "percent" | "pie" | "zones" | "level";
/**
 * 思考块 / 工具块的显示档位，与 `tui.toml` 的 `thinking_detail`、`tool_detail` 同义。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebDetailLevel".
 */
export type WebDetailLevel = "hidden" | "brief" | "full";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebHistoryScope".
 */
export type WebHistoryScope = "off" | "workspace" | "global";
/**
 * 画板全局视觉风格预设：默认手绘草图风，可切换精致几何或工程蓝图风。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebSketchStyle".
 */
export type WebSketchStyle = "hand_drawn" | "clean" | "blueprint";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebSubmitAction".
 */
export type WebSubmitAction = "steering" | "interrupt";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebTheme".
 */
export type WebTheme = "system" | "light" | "dark";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebWorkCollapse".
 */
export type WebWorkCollapse = "never" | "previous" | "all";
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceGitSwitchResult".
 */
export type WorkspaceGitSwitchResult =
  | {
      /**
       * 切换后的本地分支名。
       */
      branch: string;
      /**
       * 是否新建了本地分支（含 `create=true` 或首次 track 远程分支）。
       */
      created: boolean;
      outcome: "switched";
      /**
       * 切换前的分支名；detached HEAD 或未知时为 `None`。
       */
      previous_branch?: string | null;
      /**
       * 执行了自动暂存时携带 stash message。
       */
      stash_message?: string | null;
    }
  | {
      /**
       * Git 报告的具体冲突文件路径。
       */
      conflict_files?: string[];
      /**
       * 是否从 detached HEAD 切走。
       */
      detached?: boolean;
      /**
       * 受影响的本地变更路径预览（已截断）。
       */
      dirty_files?: string[];
      outcome: "needs_confirmation";
      /**
       * `Carry` 策略下 Git 因本地文件会被目标分支覆盖而拒绝。
       */
      overwrite_conflict?: boolean;
      status: GitWorktreeStatus;
    }
  | {
      /**
       * 补充条目（运行中会话、冲突路径或占用 worktree 路径）。
       */
      details?: string[];
      message: string;
      outcome: "blocked";
      reason: GitSwitchBlockReason;
    };
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceWorktreeOpenResult".
 */
export type WorkspaceWorktreeOpenResult =
  | {
      files: WorktreeOpenFile[];
      outcome: "needs_confirmation";
      revision: string;
    }
  | {
      outcome: "opened";
      session: SessionInfo;
    };
/**
 * 工作树准备失败后的处理方式。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorktreePrepareDecision".
 */
export type WorktreePrepareDecision = "retry" | "ignore_and_continue" | "rollback_delete";
/**
 * 删除会话时对其受管工作树的处置策略。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorktreeDeleteAction".
 */
export type WorktreeDeleteAction =
  | "default"
  | "keep"
  | "transfer_swarm"
  | "force_remove"
  | "force_remove_with_branch";

/**
 * wait_agent 返回给主代理的当前工具活动。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentActivitySnapshot".
 */
export interface AgentActivitySnapshot {
  /**
   * 当前工具调用已运行的毫秒数。
   */
  elapsed_ms: number;
  summary: string;
  tool: string;
}
/**
 * 子代理信息；`id` 直接使用持久化子会话 ID。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentInfo".
 */
export interface AgentInfo {
  /**
   * 是否正在由内核 `AgentSupervisor` 自动探测恢复（仅面向人类前端展示，不对父模型暴露）。
   */
  auto_recovering?: boolean;
  created_at_ms: number;
  cwd: string;
  id: string;
  last_message?: string | null;
  model: string;
  parent_id: string;
  /**
   * 创建时固定的角色名。
   */
  preset?: string | null;
  /**
   * 自动探测恢复时的预计下次尝试 UNIX 毫秒时间戳。
   */
  retry_at_ms?: number | null;
  status: AgentStatus;
  /**
   * 处于 `Suspended` 状态时的结构化原因。
   */
  suspend_reason?: SuspendReasonKind | null;
  title: string;
  updated_at_ms: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentListParams".
 */
export interface AgentListParams {
  /**
   * 调用方会话 ID。
   */
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentListResult".
 */
export interface AgentListResult {
  agents: AgentInfo[];
  roles: AgentRole[];
}
/**
 * 当前调用方可派发的固定角色；定义归配置所有，不向客户端开放覆盖。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentRole".
 */
export interface AgentRole {
  description: string;
  name: string;
}
/**
 * 一条代理间消息的来源元信息；随消息条目持久化。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentMessageMeta".
 */
export interface AgentMessageMeta {
  /**
   * 落库条目只可能是 `Injected` 或 `Woken`。
   */
  delivery: "injected" | "woken" | "failed";
  from_id: string;
  from_title: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentMessageParams".
 */
export interface AgentMessageParams {
  /**
   * 是否由人类用户从前端直接发送；为 true 时作为普通用户消息写入目标子代理，不包装 `<agent-message>` 来源头。
   */
  from_user?: boolean;
  message: string;
  /**
   * 调用方会话 ID。
   */
  session_id: string;
  /**
   * 代理 ID、`"parent"`（仅子代理可用）或 `"all"`（全部运行中的平级代理）。
   */
  target: string;
}
/**
 * 单个目标的投递回执。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentMessageReceipt".
 */
export interface AgentMessageReceipt {
  agent_id: string;
  error?: string | null;
  outcome: AgentMessageOutcome;
  title: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentMessageResult".
 */
export interface AgentMessageResult {
  /**
   * 每个目标一条，按解析顺序。
   */
  receipts: AgentMessageReceipt[];
}
/**
 * 一个可用 agent。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentProfile".
 */
export interface AgentProfile {
  /**
   * 描述；`None` 表示未配置。
   */
  description?: string | null;
  /**
   * 展示名。
   */
  display_name: string;
  /**
   * agent ID。
   */
  id: string;
}
/**
 * 子代理最近一次可观测进展及距今时间。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentProgressSnapshot".
 */
export interface AgentProgressSnapshot {
  /**
   * 距最近一次工具开始或完成事件的毫秒数。
   */
  age_ms: number;
  event: AgentProgressEvent;
  summary: string;
}
/**
 * 子代理终态结果的来源。进程结束不代表验收通过，搭档的交付结论单独展示。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentResultMeta".
 */
export interface AgentResultMeta {
  agent_id: string;
  /**
   * 仅 Sidekick 交付结构化报告时存在，取自内置结果 schema 的 status 字段。
   */
  sidekick_status?: string | null;
  status: AgentStatus;
  title: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentRetryParams".
 */
export interface AgentRetryParams {
  /**
   * 要重试的直接子代理 ID。
   */
  agent_id: string;
  /**
   * 父会话 ID。
   */
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentRetryResult".
 */
export interface AgentRetryResult {
  agent: AgentInfo;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentSpawnParams".
 */
export interface AgentSpawnParams {
  /**
   * 已注册且启用的固定角色；角色模型、提示词和工具面不接受调用方覆盖。
   */
  role: string;
  /**
   * 调用方会话 ID。
   */
  session_id: string;
  task: string;
  title?: string | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentSpawnResult".
 */
export interface AgentSpawnResult {
  agent: AgentInfo;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentStopParams".
 */
export interface AgentStopParams {
  agent_id: string;
  reason?: string | null;
  /**
   * 调用方会话 ID。
   */
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentStopResult".
 */
export interface AgentStopResult {
  status: AgentStatus;
  stopped: boolean;
}
/**
 * 单个被等待代理的快照。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentWaitEntry".
 */
export interface AgentWaitEntry {
  /**
   * 当前仍在执行的工具调用，包含并行调用。
   */
  current_activity?: AgentActivitySnapshot[];
  finish_reason?: FinishReason | null;
  id: string;
  /**
   * 最近一次可观测工具进展；不代表模型当前是否在推理。
   */
  last_progress?: AgentProgressSnapshot | null;
  message?: Message | null;
  status: AgentStatus;
  /**
   * Fusion 契约声明的结构化交付；自由文本角色为 `None`。
   */
  structured_result?: {
    [k: string]: unknown;
  };
  title: string;
}
/**
 * 一条对话消息。
 *
 * 角色与内容块合法组合（编码器在历史完整性校验中强制执行）：
 *
 * | 角色 | 允许的内容块 |
 * |---|---|
 * | `System` / `Developer` | `Text` |
 * | `User` | `Text`、`Image`、`Media` |
 * | `Assistant` | `Text`、`Reasoning`、`ToolCall` |
 * | `Tool` | 恰好一个 `ToolResult` |
 * | `Custom` | `Text` |
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "Message".
 */
export interface Message {
  /**
   * 内容块，顺序即线上顺序（Anthropic 下与线上块顺序一致）。
   */
  content: ContentPart[];
  /**
   * 消息角色。
   */
  role: "System" | "Developer" | "User" | "Assistant" | "Tool" | "Custom";
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "Media".
 */
export interface Media {
  path: string;
  sha256: string;
  size: number;
}
/**
 * Responses reasoning 的持久化表示。flatten 保持既有会话的 Item JSON 可读，
 * 本地字段独立于 raw，编码请求时只发送 raw，绝不改写 summary 或加密数据。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ReasoningItem".
 */
export interface ReasoningItem {
  /**
   * 仅用于展示的流式文本，终态缺摘要时保留已收到的内容。
   */
  _moc_display_text?: string | null;
  [k: string]: unknown;
}
/**
 * 一次工具调用。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolCall".
 */
export interface ToolCall {
  /**
   * 参数 JSON 字符串，原样保留线上字节（流式增量拼接、回传时逐字节一致）。
   */
  arguments: string;
  /**
   * 调用 ID；工具结果靠它与调用配对。
   */
  id: string;
  /**
   * 工具名。
   */
  name: string;
}
/**
 * 一条工具执行结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolResult".
 */
export interface ToolResult {
  /**
   * 结果文本；多模态结果由 core 转成文本描述后传入。
   */
  content: string;
  /**
   * 结果携带的图片。Anthropic 原生随 tool_result 传递；Chat / Responses 的
   * tool 角色只收文本，编码器会把图片转成紧随其后的 user 消息。
   * 仅允许 [`ImageSource::Base64`]：URL 来源对 tool 结果无意义。
   */
  images?: ImageSource[];
  /**
   * 是否为失败结果（Anthropic 有对应字段，其余协议由 core 拼进文本）。
   */
  is_error: boolean;
  /**
   * 对应的 [`ToolCall::id`]。
   */
  tool_call_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentWaitParams".
 */
export interface AgentWaitParams {
  /**
   * 省略或空 = 全部运行中的直接子代理。
   */
  agent_ids?: string[] | null;
  /**
   * 调用方会话 ID。
   */
  session_id: string;
  /**
   * 最长等待时间；省略用默认 180 秒。
   */
  timeout_secs?: number | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AgentWaitResult".
 */
export interface AgentWaitResult {
  /**
   * 本次等待覆盖的全部代理快照（按解析顺序）。
   */
  agents: AgentWaitEntry[];
  /**
   * 有消息待投递（子代理消息或用户补充消息），将在下一轮输入中出现。
   */
  messages_pending: boolean;
  /**
   * 至少一个代理已进入终态。
   */
  settled: boolean;
  /**
   * 等待窗口到期时仍无终态或待投递消息。
   */
  timed_out: boolean;
}
/**
 * 一次执行权限裁决的摘要，不含请求、证据及模型自由文本。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ApprovalSummary".
 */
export interface ApprovalSummary {
  duration_ms: number;
  fallback?: string | null;
  input_tokens: number;
  model: string;
  output_tokens: number;
  source: string;
  verdict: string;
}
/**
 * 一个问题对应的选择或自定义输入。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AskAnswer".
 */
export interface AskAnswer {
  /**
   * 自定义补充附带的多模态片段（图片与按路径引用的文件；正文文本仍放 `custom`）。
   */
  attachments?: InputPart[];
  custom?: string | null;
  id: string;
  selected: string[];
}
/**
 * 一个用户可选答案。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AskOption".
 */
export interface AskOption {
  description?: string | null;
  label: string;
  /**
   * 聚焦该项时展示的预览内容（markdown，等宽框内渲染），用于
   * ASCII 示意图、代码片段等需要肉眼对比的候选；仅单选问题支持。
   */
  preview?: string | null;
  /**
   * 可选 1–2 词短签（如 `"SQLite"`、`"JWT"`），供决策面包屑展示；`label` 本身已很短时可省略。
   */
  tag?: string | null;
}
/**
 * 一次或多次用户提问。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AskParams".
 */
export interface AskParams {
  prompt_id: string;
  questions: AskQuestion[];
  request_id: string;
  session_id: string;
}
/**
 * 一个问题及其候选答案。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AskQuestion".
 */
export interface AskQuestion {
  header?: string | null;
  id: string;
  multi: boolean;
  options: AskOption[];
  question: string;
  /**
   * 模型推荐的选项下标；空集合表示没有推荐项。下标必须落在选项范围内且
   * 不得重复，单选问题最多一个，多选问题可包含多个。
   */
  recommended?: number[];
}
/**
 * 前端为问题返回的答案集合。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "AskResult".
 */
export interface AskResult {
  answers: AskAnswer[];
}
/**
 * 用量。
 */
export interface Usage {
  /**
   * 写入提示缓存的输入 token 数（Anthropic 专有）。
   */
  cache_creation_input_tokens?: number | null;
  /**
   * 命中提示缓存的输入 token 数。
   */
  cached_input_tokens?: number | null;
  /**
   * 完整输入 token 数，含缓存命中与缓存写入部分。
   */
  input_tokens: number;
  /**
   * 输出 token 数。
   */
  output_tokens: number;
  /**
   * 思维链 token 数。
   */
  reasoning_tokens?: number | null;
  /**
   * 上游给出的总量；缺失时为 `None`。
   */
  total_tokens?: number | null;
}
/**
 * 命令来源及上下文可见性；随执行结果持久化。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BashCommand".
 */
export interface BashCommand {
  command: string;
  exclude_from_context?: boolean;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BashParams".
 */
export interface BashParams {
  command: BashCommand;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BashResult".
 */
export interface BashResult {
  duration_ms: number;
  result: ToolResult;
  status: ToolStatus;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BoostAbandonParams".
 */
export interface BoostAbandonParams {
  session_id: string;
  task_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BoostStartParams".
 */
export interface BoostStartParams {
  input: InputPart[];
  session_id: string;
}
/**
 * 只展示当前轮次，报告和模型上下文不随每次更新重复发送。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BoostSummary".
 */
export interface BoostSummary {
  improver?: string | null;
  kind?: BoostKind | null;
  max_rounds: number;
  phase: BoostPhase;
  round: number;
  suspended?: string | null;
  task_id: string;
  worker?: string | null;
}
/**
 * 浏览器动作视觉提示（用于 WebUI Canvas 光标与意图胶囊动画）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserActionHint".
 */
export interface BrowserActionHint {
  action: string;
  click_seq?: number;
  cursor_state: BrowserCursorState;
  height?: number | null;
  label: string;
  /**
   * 当前页面视觉明暗主题（用于自适应 AI 光标外圈与高对比描边）。
   */
  page_theme?: "light" | "dark";
  scroll_direction?: BrowserScrollDirection | null;
  session_id: string;
  timestamp_ms: number;
  width?: number | null;
  x?: number | null;
  y?: number | null;
}
/**
 * 单个探测到的 Chromium 候选。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserCandidateInfo".
 */
export interface BrowserCandidateInfo {
  name: string;
  note?: string | null;
  origin: BrowserOrigin;
  path: string;
  usable: boolean;
  version?: string | null;
}
/**
 * `browser/control` 参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserControlParams".
 */
export interface BrowserControlParams {
  action: BrowserControlAction;
  session_id: string;
  /**
   * 仅 `launch` 时可选指定初始导航地址。
   */
  url?: string | null;
}
/**
 * `browser/control` 响应。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserControlResult".
 */
export interface BrowserControlResult {
  state: BrowserStateSnapshot;
}
/**
 * 单个会话的浏览器状态快照（供 `browser/control` 与 `SessionUpdate::BrowserStateChanged` 共用）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserStateSnapshot".
 */
export interface BrowserStateSnapshot {
  active: boolean;
  agent_busy?: boolean;
  agent_waiting_control?: boolean;
  can_go_back?: boolean;
  can_go_forward?: boolean;
  click_seq?: number;
  console_error_count?: number;
  control_mode: BrowserControlMode;
  cursor_state: BrowserCursorState;
  favicon?: string | null;
  headless: boolean;
  is_loading?: boolean;
  last_action_label?: string | null;
  load_error?: BrowserLoadError | null;
  network_error_count?: number;
  /**
   * 当前页面视觉明暗主题（用于自适应 AI 光标外圈与高对比描边）。
   */
  page_theme?: "light" | "dark";
  pause_reason?: string | null;
  scroll_direction?: BrowserScrollDirection | null;
  /**
   * 页面连接安全等级（地址栏锁/告警图标依据）。
   */
  security?: "secure" | "local" | "insecure" | "error";
  session_id: string;
  step_started_at_ms?: number | null;
  tab_count: number;
  tabs?: BrowserTabInfo[];
  title: string;
  url: string;
  viewport_height: number;
  viewport_width: number;
}
/**
 * 主文档导航失败摘要（用于画布错误遮罩层）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserLoadError".
 */
export interface BrowserLoadError {
  code: string;
  message: string;
  url: string;
}
/**
 * 单个浏览器页签摘要（用于 WebUI 多标签条展示与切换）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserTabInfo".
 */
export interface BrowserTabInfo {
  active: boolean;
  can_go_back?: boolean;
  can_go_forward?: boolean;
  favicon?: string | null;
  id: string;
  is_loading?: boolean;
  load_error?: BrowserLoadError | null;
  /**
   * 浏览器页签归属方。
   */
  owner?: "agent" | "human";
  /**
   * 页面连接安全等级（地址栏锁/告警图标依据）。
   */
  security?: "secure" | "local" | "insecure" | "error";
  title: string;
  url: string;
}
/**
 * 浏览器设置页复用探测结果，手动刷新时重新扫描。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserProbeParams".
 */
export interface BrowserProbeParams {
  refresh?: boolean;
}
/**
 * `browser/probe` 响应。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserProbeResult".
 */
export interface BrowserProbeResult {
  candidates: BrowserCandidateInfo[];
  guidance?: string | null;
  platform: string;
  resolved?: BrowserCandidateInfo | null;
  wsl_mode: BrowserWslMode;
}
/**
 * `browser/reset_profile` 参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserResetProfileParams".
 */
export interface BrowserResetProfileParams {
  /**
   * 浏览器运行中是否先强制关闭再清空目录。
   */
  force?: boolean;
}
/**
 * `browser/reset_profile` 响应。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserResetProfileResult".
 */
export interface BrowserResetProfileResult {
  ok: boolean;
  removed_path?: string | null;
  warning?: string | null;
}
/**
 * `browser/test` 参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserTestParams".
 */
export interface BrowserTestParams {
  cdp_url?: string | null;
  executable?: string | null;
}
/**
 * `browser/test` 响应。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BrowserTestResult".
 */
export interface BrowserTestResult {
  error?: string | null;
  name?: string | null;
  ok: boolean;
  path?: string | null;
  version?: string | null;
}
/**
 * `session/btw_cancel` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BtwCancelParams".
 */
export interface BtwCancelParams {
  /**
   * Core 分配的操作 ID；优先于 `request_id` 定位。
   */
  operation_id?: string | null;
  /**
   * 要取消的旁路请求（按前端请求号定位；省略时可按 `operation_id` 或当前在飞旁路取消）。
   */
  request_id?: number | null;
  /**
   * 目标会话。
   */
  session_id: string;
}
/**
 * `session/btw_cancel` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BtwCancelResult".
 */
export interface BtwCancelResult {
  /**
   * 是否真的停下了该请求；请求已结束或身份不匹配时为 `false`。
   */
  cancelled: boolean;
}
/**
 * 一轮已完成的旁路问答，由前端回放。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BtwExchange".
 */
export interface BtwExchange {
  /**
   * 当时的完整回答。
   */
  answer: string;
  /**
   * 用户问题。
   */
  question: string;
}
/**
 * `session/btw` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BtwParams".
 */
export interface BtwParams {
  /**
   * 最近的有效旁路问答，最多 [`MAX_BTW_HISTORY_TURNS`] 轮。
   */
  history?: BtwExchange[];
  /**
   * 本次问题；只接受纯文本，不展开附件或资源 URI。
   */
  question: string;
  /**
   * 前端生成的请求身份；通知、结果与取消都用它匹配。
   */
  request_id: number;
  /**
   * 目标会话；旁路读取它的当前已提交上下文。
   */
  session_id: string;
}
/**
 * `session/btw` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BtwResult".
 */
export interface BtwResult {
  /**
   * 结束原因。
   */
  finish_reason:
    | "Stop"
    | "StopSequence"
    | "Length"
    | "ToolCalls"
    | "ContentFilter"
    | "Refusal"
    | "PauseTurn"
    | "Cancelled"
    | "Interrupted"
    | "LoopDetected"
    | "MaxTurns"
    | {
        Other: string;
      };
  /**
   * 实际回放的历史轮数；预算不足时会少于请求里的轮数。
   */
  history_turns_used: number;
  /**
   * 本次实际使用的模型选择器。
   */
  model: string;
  /**
   * 与请求相同的身份。
   */
  request_id: number;
  /**
   * 会话 ID。
   */
  session_id: string;
  /**
   * 权威回答正文；被取消时是已收到的部分内容。
   */
  text: string;
  usage: Usage1;
}
/**
 * 本次请求的 token 用量；只供前端旁路面板展示，不写入会话统计。
 */
export interface Usage1 {
  /**
   * 写入提示缓存的输入 token 数（Anthropic 专有）。
   */
  cache_creation_input_tokens?: number | null;
  /**
   * 命中提示缓存的输入 token 数。
   */
  cached_input_tokens?: number | null;
  /**
   * 完整输入 token 数，含缓存命中与缓存写入部分。
   */
  input_tokens: number;
  /**
   * 输出 token 数。
   */
  output_tokens: number;
  /**
   * 思维链 token 数。
   */
  reasoning_tokens?: number | null;
  /**
   * 上游给出的总量；缺失时为 `None`。
   */
  total_tokens?: number | null;
}
/**
 * Core 内存中保留的有界旁路问答轮次投影（`btw` 不写入 JSONL，靠它跨断线恢复完整问答）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "BtwTurnSnapshot".
 */
export interface BtwTurnSnapshot {
  answer?: string;
  error?: string | null;
  finish_reason?: FinishReason | null;
  model?: string | null;
  operation_id: string;
  question: string;
  reasoning?: string;
  request_id: number;
  result?: BtwResult | null;
  status: BtwTurnStatus;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "CatalogModel".
 */
export interface CatalogModel {
  /**
   * 上游返回或按模型系列推断的上下文窗口 token 数。
   */
  context_window?: number | null;
  /**
   * 仅在目录明确声明决策能力或查询的是专用决策目录时提供。
   */
  decision_dialect?: DecisionDialect | null;
  /**
   * 是否支持 Fast Mode。
   */
  fast_mode?: boolean | null;
  id: string;
  /**
   * 是否为图片生成模型。
   */
  image_gen?: boolean | null;
  /**
   * 上游返回或推断的输入模态（如 `["text", "image"]`）。
   */
  input?: string[] | null;
  /**
   * 上游返回或推断的单次最大输出 token 数。
   */
  max_output_tokens?: number | null;
  name: string;
  /**
   * 上游返回的每百万 token 定价（美元）。
   */
  pricing?: ModelPricing | null;
  /**
   * 上游返回或推断的推理能力。
   */
  reasoning?: boolean | null;
}
/**
 * 每百万 token 定价（美元）。
 *
 * `input` / `output` 必填；缓存两项选填，未配置时前端可按全价估算或跳过。
 * 注意 moc-llm 的 `Usage::input_tokens` 已折入缓存命中部分，费用应按
 * `input - cached` 计非命中输入、`cached` 按 `cache_read` 单价计。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ModelPricing".
 */
export interface ModelPricing {
  /**
   * 缓存命中输入，每百万 token；`None` 表示未配置。
   */
  cache_read?: number | null;
  /**
   * 缓存写入输入，每百万 token；`None` 表示未配置。
   */
  cache_write?: number | null;
  /**
   * 非缓存输入，每百万 token。
   */
  input: number;
  /**
   * 输出，每百万 token。
   */
  output: number;
}
/**
 * Markdown 表格的表头与行。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ChartAnalyzeParams".
 */
export interface ChartAnalyzeParams {
  header: string[];
  rows: string[][];
}
/**
 * 可绘图时返回 Core `ChartSpec` 的 JSON 表示，不可绘图时为空对象。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ChartAnalyzeResult".
 */
export interface ChartAnalyzeResult {
  spec?: unknown;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ChatHistoryPreview".
 */
export interface ChatHistoryPreview {
  child_groups?: HistoryChildGroup[];
  /**
   * 条目 ID → 保留位置但省略了全文的内容块下标。
   */
  deferred_entries?: {
    [k: string]: number[];
  };
  /**
   * 首屏正文之前的工具改动统计，补丁正文按 target 读取。
   */
  earlier_changes?: HistoryWorkChange[];
  /**
   * `earlier_turns` 内各用户消息轮的轻量导航索引（按时间正序），供侧边 Turn Rail 预览与跨页直达。
   */
  earlier_outline?: HistoryTurnOutline[];
  /**
   * 以 partial_user 或页首为边界，此前可随机读取的完整轮数。
   */
  earlier_turns?: number;
  /**
   * 条目 ID → 只预取统计的顶层工具补丁。
   */
  entry_changes?: {
    [k: string]: HistoryFileStat[];
  };
  /**
   * 回复 ID → 回复之前折叠的工作段，展开时才读取明细。
   */
  folded_work?: {
    [k: string]: HistoryWork;
  };
  /**
   * 详情窗口投影时已统计的 JSON 字节数，供浏览器估算缓存体积。
   */
  preview_bytes?: number;
  /**
   * 工具调用 ID → 被省略结果的计数。
   */
  result_stats?: {
    [k: string]: HistoryResultStat;
  };
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "HistoryChildGroup".
 */
export interface HistoryChildGroup {
  /**
   * Changes 与工作段计数使用统计，不需预取每个子调用的补丁。
   */
  changes?: HistoryChildChange[];
  count: number;
  parent_tool_call_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "HistoryChildChange".
 */
export interface HistoryChildChange {
  files: HistoryFileStat[];
  id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "HistoryFileStat".
 */
export interface HistoryFileStat {
  added: number;
  path: string;
  removed: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "HistoryWorkChange".
 */
export interface HistoryWorkChange {
  at_ms: number;
  files: HistoryFileStat[];
  name: string;
  target: HistoryViewTarget;
  tool_call_id: string;
}
/**
 * 历史轮次轻量导航条目：仅承载侧边刻度跳转与悬浮预览所需摘要，不含完整正文。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "HistoryTurnOutline".
 */
export interface HistoryTurnOutline {
  /**
   * 用户消息毫秒时间戳。
   */
  at_ms: number;
  /**
   * 该轮用户消息条目 ID，历史页挂载后用于精确对齐目标气泡。
   */
  entry_id: string;
  /**
   * 用户消息纯文本短摘要（剥离注入附件并截断）。
   */
  prompt: string;
  /**
   * 该轮最终助手回复纯文本短摘要；无正文回复时省略。
   */
  reply?: string;
  /**
   * 在 `earlier_turns` 中的 0-based 轮次下标，对应 `HistoryViewTarget::Turns { offset }`。
   */
  turn_offset: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "HistoryWork".
 */
export interface HistoryWork {
  at_ms: number;
  changes?: HistoryWorkChange[];
  first_id: string;
  /**
   * 复制整轮回复时需要一并取回中间正文。
   */
  has_text: boolean;
  last_id: string;
  /**
   * 后续各页相对 first_id 的条目偏移，不拆开调用与结果。
   */
  page_starts?: number[];
}
/**
 * 按完整结果统计的计数，口径与 web 工具摘要相同；零值省略。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "HistoryResultStat".
 */
export interface HistoryResultStat {
  /**
   * find 返回的路径数。
   */
  find_paths?: number;
  /**
   * grep 有匹配的文件数。
   */
  grep_files?: number;
  /**
   * grep 匹配行数。
   */
  grep_matches?: number;
  /**
   * read 实际交付的行数。
   */
  read_lines?: number;
}
/**
 * 枚举候选：`value` 是写入配置的原文，`label` 是界面展示的说明。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ChoiceOption".
 */
export interface ChoiceOption {
  label: string;
  value: string;
}
/**
 * 前端能力。
 *
 * `permission_requests = false` 表示这个前端弹不出权限询问（如无交互的 `webui`
 * 后台任务），core 应改走自身策略而不是发反向请求。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ClientCapabilities".
 */
export interface ClientCapabilities {
  /**
   * 能否处理 [`crate::methods::ask::AskParams`] 反向请求。
   */
  ask_requests?: boolean;
  /**
   * 能否处理 [`crate::methods::permission::PermissionRequestParams`]。
   */
  permission_requests?: boolean;
}
/**
 * 前端自报家门。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ClientInfo".
 */
export interface ClientInfo {
  /**
   * 前端形态，约定值 `tui` / `webui` / `desktop`；其它取值自由。
   */
  frontend: string;
  /**
   * 前端程序名，如 `moc-tui`。
   */
  name: string;
  /**
   * 前端版本。
   */
  version: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ClientUpdateCapabilitiesParams".
 */
export interface ClientUpdateCapabilitiesParams {
  capabilities: ClientCapabilities;
}
/**
 * 可序列化的结构化参数元数据（内置 `/commands.json` 与插件 `plugin/list` 共用）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "CommandParamMeta".
 */
export interface CommandParamMeta {
  acceptsText?: boolean;
  choices?: ParamChoiceMeta[];
  defaultAvailableDuringTask?: boolean | null;
  defaultBehavior?: string | null;
  defaultConflicts?: SessionConflictTag[];
  defaultRequires?: SessionRequirementTag[];
  description: string;
  dynamic?: DynamicSource | null;
  kind: ParamKind;
  name: string;
  placeholder?: string | null;
  required: boolean;
  textAvailableDuringTask?: boolean | null;
  textConflicts?: SessionConflictTag[];
  textRequires?: SessionRequirementTag[];
}
/**
 * 可序列化的静态枚举 / 子命令候选元数据（内置命令零拷贝借用，插件命令持有所有权）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ParamChoiceMeta".
 */
export interface ParamChoiceMeta {
  availableDuringTask?: boolean | null;
  conflicts?: SessionConflictTag[];
  description: string;
  label?: string | null;
  params?: CommandParamMeta[];
  requires?: SessionRequirementTag[];
  value: string;
}
/**
 * 一次上下文压缩的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "CompactResult".
 */
export interface CompactResult {
  duration_ms?: number | null;
  /**
   * 最终 checkpoint 的稳定条目 ID；无操作或旧服务端没有此字段。
   */
  entry_id?: string | null;
  /**
   * 本次是否由模型重新生成了摘要；`false` 表示只裁剪了历史（`shake`）。
   */
  full: boolean;
  method: string;
  /**
   * 本次生成摘要实际使用的模型选择器；无操作、纯裁剪（未复用摘要）或旧服务端没有此字段。
   */
  model?: string | null;
  /**
   * 逐阶段 token 变化；无操作与旧服务端没有此字段。
   */
  stages?: CompactStage[];
  summary_chars: number;
  tokens_after: number;
  tokens_before: number;
}
/**
 * 一次压缩尝试里的一个阶段：本地裁剪或模型摘要。
 *
 * 阶段按执行顺序首尾相接：首段 `tokens_before` 等于整次压缩的起点，末段 `tokens_after`
 * 等于整次压缩的终点。旧日志没有阶段链。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "CompactStage".
 */
export interface CompactStage {
  /**
   * 本阶段实际执行的方法：`shake` / `soft` / `grok_build` / `eocc`。
   */
  method: string;
  tokens_after: number;
  tokens_before: number;
}
/**
 * 上下文压缩的展示信息；不包含摘要正文，也不进入模型上下文。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "CompactionInfo".
 */
export interface CompactionInfo {
  /**
   * 压缩开始至 checkpoint 提交前的耗时；旧日志没有此字段。
   */
  duration_ms?: number | null;
  /**
   * 本次是否由模型重新生成了摘要；`false` 表示只裁剪了历史。旧日志没有此字段。
   */
  full?: boolean | null;
  method: string;
  /**
   * 本次摘要使用的模型选择器；旧日志或纯本地裁剪未记录时省略。
   */
  model?: string | null;
  /**
   * 逐阶段 token 变化；旧日志没有此字段。
   */
  stages?: CompactStage[];
  tokens_after: number;
  tokens_before: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ConfigField".
 */
export interface ConfigField {
  advanced: boolean;
  description: string;
  kind: FieldKind;
  label: string;
  /**
   * 路径按段保存，供应商与模型名称中的点号不会被误拆。
   */
  path: string[];
  tab: string;
}
/**
 * `config/get` 的参数：空对象。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ConfigGetParams".
 */
export interface ConfigGetParams {}
/**
 * `config/get` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ConfigGetResult".
 */
export interface ConfigGetResult {
  /**
   * 可用 agent。
   */
  agents: AgentProfile[];
  /**
   * core 的当前工作目录（`session/new` 不带 `cwd` 时用它）。
   */
  cwd: string;
  /**
   * 默认 agent ID。
   */
  default_agent?: string | null;
  /**
   * 最近主动选择且在当前配置可用的完整模型 selector；供新会话使用。
   */
  default_model?: string | null;
  /**
   * 内置默认工作区路径（用户主目录下的 `MocProject`）；缺少主目录时为空。
   */
  default_workspace?: string | null;
  /**
   * 特性开关快照（`[features]` 覆盖合成后的有效状态）；旧报文没有时按注册表默认。
   */
  features?: {
    [k: string]: boolean;
  };
  /**
   * `[models.fusion]` 配置的组合；两侧都配置时才有值。
   */
  fusion?: FusionPair | null;
  /**
   * 顶层 `language` 配置原始值（`""`/`auto`/`zh`/`en`）；`auto` 的解析由前端自己定
   * （Web 按 navigator.language，TUI 按进程环境）。旧报文没有时按 `auto` 处理。
   */
  language?: string | null;
  /**
   * 按模型 ID 记忆的最近一次主动选择的思考等级；仅包含当前配置可用且受该模型支持的等级，
   * 不受 `[models] recent` 条数截断影响。
   */
  model_levels?: {
    [k: string]: string;
  };
  /**
   * 可用模型。
   */
  models: ModelInfo[];
  /**
   * 固定的可用裸模型 ID，按固定时间倒序，不占最近使用名额。
   */
  pinned_models?: string[];
  /**
   * 最近主动选择且在当前配置可用的完整 selector，新到旧，至多 `[models] recent` 条；
   * 同一模型只保留最近一次的思考等级，Fusion 组合整体算一条。
   */
  recent_models?: string[];
  /**
   * 排除固定项后补足名额的最近使用列表；支持固定分组的前端使用此字段。
   * `None` 表示旧服务端尚未提供，空数组表示没有未固定的最近模型。
   */
  unpinned_recent_models?: string[] | null;
}
/**
 * Fusion 组合的两侧模型，均为规范 `供应商/模型:等级` selector。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FusionPair".
 */
export interface FusionPair {
  /**
   * 主导模型：规划、调查、评审与对话。
   */
  lead: string;
  /**
   * 执行模型：实现、构建与测试。
   */
  sidekick: string;
}
/**
 * 一个可用模型。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ModelInfo".
 */
export interface ModelInfo {
  /**
   * 在线价格源匹配到的基准单价（仅在存在手动覆写且同时命中在线目录时下发，供设置页回显与单项覆写）。
   */
  auto_pricing?: ModelPricing | null;
  /**
   * `auto_pricing` 对应的在线来源信息。
   */
  auto_pricing_origin?: PricingOrigin | null;
  /**
   * 上下文窗口 token 数；`None` 表示未配置。
   */
  context_window?: number | null;
  /**
   * 展示名。
   */
  display_name: string;
  /**
   * 是否支持 Fast Mode（模型配置 `fast_mode = true`）；前端只在支持时展示开关。
   */
  fast_mode?: boolean;
  /**
   * 模型 ID，`session/new` 的 `model` 用它。
   */
  id: string;
  /**
   * 模型接受的输入模态；空表示未声明（按纯文本处理）。
   */
  inputs?: ModelInput[];
  /**
   * 单次输出上限；`None` 表示未配置。
   */
  max_output_tokens?: number | null;
  /**
   * 每百万 token 定价（美元）；`None` 表示未配置且未能自动匹配，前端应隐藏费用段。
   */
  pricing?: ModelPricing | null;
  /**
   * 模型定价来源（手动配置或在线自动匹配）；未定价时为 `None`。
   */
  pricing_origin?: PricingOrigin | null;
  /**
   * 模型允许选择的思考等级；`None` 表示前端使用默认集合。
   */
  thinking_levels?: string[] | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SettingsDocument".
 */
export interface SettingsDocument {
  defaults: unknown;
  /**
   * 目标文件的显式覆盖项，保存时只提交此对象，不回填所有默认值。
   */
  document: {
    [k: string]: unknown;
  };
  effective: unknown;
  fields: ConfigField[];
  inherited: unknown;
  model_template: unknown;
  path: string;
  provider_template: unknown;
  revision: string;
}
/**
 * 供应商连通性测试结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ProviderTestResult".
 */
export interface ProviderTestResult {
  endpoint: string;
  latency_ms: number;
  message: string;
  models_count?: number | null;
  ok: boolean;
  status?: number | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "DecisionTestResult".
 */
export interface DecisionTestResult {
  latency_ms: number;
  response: DecisionResponse;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "DecisionResponse".
 */
export interface DecisionResponse {
  answers: {
    [k: string]: DecisionAnswer;
  };
  usage?: DecisionUsage | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "DecisionUsage".
 */
export interface DecisionUsage {
  input_tokens: number;
  output_tokens?: number | null;
}
/**
 * Shell 可用性检测结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ShellTestResult".
 */
export interface ShellTestResult {
  /**
   * 检测识别到的 shell 类型标签（如 `bash` / `zsh` / `fish` / `pwsh`）。
   */
  kind?: string | null;
  message: string;
  ok: boolean;
  /**
   * 实际解析到的可执行文件绝对路径。
   */
  path?: string | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "MaintenanceReport".
 */
export interface MaintenanceReport {
  applied: boolean;
  bytes: number;
  protected: number;
  removed: string[];
  storage?: StorageReport | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "StorageReport".
 */
export interface StorageReport {
  artifacts_days: number;
  enabled: boolean;
  logs_days: number;
  samples: StorageSample[];
  sessions: SessionStorage[];
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "StorageSample".
 */
export interface StorageSample {
  at_ms: number;
  bytes: number;
}
/**
 * 主会话及其子代理的文件长度（按磁盘上的压缩格式计）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionStorage".
 */
export interface SessionStorage {
  attachments: number;
  busy: boolean;
  cleanup: StorageGroup[];
  cwd: string;
  history: number;
  id: string;
  logs: number;
  outputs: number;
  protected: boolean;
  title: string;
  updated_at_ms: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "StorageGroup".
 */
export interface StorageGroup {
  bytes: number;
  count: number;
  kind: StorageKind;
  token: string;
}
/**
 * 在线模型价格目录整体状态与覆盖统计。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PricingCatalogStatus".
 */
export interface PricingCatalogStatus {
  /**
   * 当前生效的模型价格别名映射（源模型 ID → 绑定目标模型 ID）。
   */
  aliases?: {
    [k: string]: string;
  };
  /**
   * 是否启用在线价格自动匹配。
   */
  auto: boolean;
  /**
   * 当前已配置对话模型总数。
   */
  configured_models: number;
  /**
   * 最近一次成功同步或校验的 Unix 毫秒时间戳。
   */
  last_updated_at_ms?: number | null;
  /**
   * 当前已配置对话模型中拥有有效价格（手动或自动匹配）的数量。
   */
  matched_models: number;
  /**
   * 下一次计划自动更新的 Unix 毫秒时间戳；关闭定时更新时为空。
   */
  next_refresh_at_ms?: number | null;
  /**
   * 自动定时更新间隔（小时）；0 表示关闭定时更新。
   */
  refresh_interval_hours: number;
  /**
   * 当前是否正在执行刷新。
   */
  refreshing: boolean;
  /**
   * 按匹配优先级排列的各在线源状态。
   */
  sources?: PricingSourceStatus[];
  /**
   * 所有启用源当前缓存的模型价格总条数。
   */
  total_models: number;
  /**
   * 当前未定价的已配置对话模型及其自动推荐候选。
   */
  unpriced_models?: UnpricedModelInfo[];
}
/**
 * 单个在线价格源的同步状态。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PricingSourceStatus".
 */
export interface PricingSourceStatus {
  /**
   * 最近一次成功校验（含 HTTP 304）的 Unix 毫秒时间戳。
   */
  checked_at_ms?: number | null;
  /**
   * 最近一次同步错误信息；成功时为空。
   */
  error?: string | null;
  /**
   * 最近一次拉取到新数据的 Unix 毫秒时间戳。
   */
  fetched_at_ms?: number | null;
  /**
   * 源标识（`models.dev`、`litellm`、`openrouter` 或自定义 URL）。
   */
  id: string;
  /**
   * 本地缓存中该源收录的模型价格条数。
   */
  model_count: number;
  /**
   * 同步状态：`ok` / `not_modified` / `error` / `pending`。
   */
  status: string;
  /**
   * 实际拉取 URL。
   */
  url: string;
}
/**
 * 当前未获得定价的已配置模型及其自动推荐候选。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "UnpricedModelInfo".
 */
export interface UnpricedModelInfo {
  /**
   * 模型 ID（`provider/model`）。
   */
  model_id: string;
  /**
   * 基于在线价格缓存自动推荐的最佳候选列表（按相关度降序）。
   */
  suggestions?: PricingCandidate[];
}
/**
 * 可用于绑定模型价格别名的在线目录候选条目。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PricingCandidate".
 */
export interface PricingCandidate {
  /**
   * 在该源中的完整展示键。
   */
  matched_id: string;
  pricing: ModelPricing1;
  /**
   * 命中的在线价格源标识（如 `models.dev`、`litellm`、`openrouter` 或自定义 URL）。
   */
  source: string;
  /**
   * 写入 `models.pricing.aliases` 的目标模型标识（如 `deepseek/deepseek-v4.1-flash`）。
   */
  target: string;
}
/**
 * 每百万 token 定价（美元）。
 *
 * `input` / `output` 必填；缓存两项选填，未配置时前端可按全价估算或跳过。
 * 注意 moc-llm 的 `Usage::input_tokens` 已折入缓存命中部分，费用应按
 * `input - cached` 计非命中输入、`cached` 按 `cache_read` 单价计。
 */
export interface ModelPricing1 {
  /**
   * 缓存命中输入，每百万 token；`None` 表示未配置。
   */
  cache_read?: number | null;
  /**
   * 缓存写入输入，每百万 token；`None` 表示未配置。
   */
  cache_write?: number | null;
  /**
   * 非缓存输入，每百万 token。
   */
  input: number;
  /**
   * 输出，每百万 token。
   */
  output: number;
}
/**
 * 当前会话按阈值自动压缩的策略。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ContextCompaction".
 */
export interface ContextCompaction {
  /**
   * 当前会话是否启用按阈值自动压缩。
   */
  auto_enabled: boolean;
  /**
   * 针对当前模型解析后的阈值 token 数，可能大于上下文窗口。
   */
  threshold_tokens: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ContextContentResult".
 */
export interface ContextContentResult {
  context_window: number;
  /**
   * 当前状态无法编码成模型请求时的原因。
   */
  error?: string | null;
  model: string;
  next_cursor?: number | null;
  sections: ContextContentSection[];
  total_tokens: number;
  view_id: string;
}
/**
 * 冻结上下文中的分类或来源条目；目录与隐藏项不携带正文。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ContextContentSection".
 */
export interface ContextContentSection {
  children: number;
  /**
   * 隐藏原因；有值时不可读取正文或子节点，仍计入上下文用量。
   */
  hidden?: string | null;
  id: string;
  /**
   * `category`、`markdown` 或 `json`；不暴露编码协议的字段树。
   */
  kind: string;
  name: string;
  /**
   * 消息条目的来源分类，如 `user_input`、`assistant_output`、`tool_result`、`runtime_injection`。
   */
  origin?: string | null;
  /**
   * 消息条目编码进请求后的角色：`system`、`developer`、`user`、`assistant` 或 `tool`。
   */
  role?: string | null;
  source?: string | null;
  tokens: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ContextReadResult".
 */
export interface ContextReadResult {
  children: ContextContentSection[];
  next_cursor?: number | null;
  node_id: string;
  text?: string | null;
  view_id: string;
}
/**
 * 当前会话上下文估算结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ContextUsageResult".
 */
export interface ContextUsageResult {
  /**
   * 当前会话的阈值压缩策略。旧服务端的响应省略此字段。
   */
  compaction?: ContextCompaction | null;
  /**
   * 模型上下文窗口上限。
   */
  context_window: number;
  /**
   * 按来源分类：`system`、`AGENTS.md`、`skills`、`tools`、`messages`；
   * 插件贡献提示词时额外显示 `plugins`。运行时提醒与工具结果归入 `messages`。
   */
  sections: ContextUsageSection[];
  /**
   * 所有组成部分合计。
   */
  total_tokens: number;
}
/**
 * 一项上下文组成部分。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ContextUsageSection".
 */
export interface ContextUsageSection {
  /**
   * 展示名称，直接显示在上下文占用窗的分块列表里。
   */
  name: string;
  /**
   * 估算 token 数。
   */
  tokens: number;
}
/**
 * 疑似上游路由异常或模型降智的实验性检测提醒（仅供前端展示与静音，不进入模型上下文）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "DegradationNoticeInfo".
 */
export interface DegradationNoticeInfo {
  /**
   * 用户是否已手动忽略当前这一波提醒。
   */
  dismissed?: boolean;
  /**
   * 展开 `Details` 展示的详细数值证据。
   */
  evidence?: string[];
  /**
   * 触发该提醒时的模型选择器。
   */
  model: string;
  /**
   * 命中的检测通道（如 `"upstream_tokens"`、`"behavior_loop"`）。
   */
  signals?: string[];
  /**
   * 折叠态单行展示的核心指标简写。
   */
  summary: string;
  /**
   * 同一波异常的稳定标识；后续升级证据与点击 Dismiss 均按此 ID 原地关联。
   */
  wave_id: string;
}
/**
 * 一段连续变更：变更行 + 两侧上下文行。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "DiffHunk".
 */
export interface DiffHunk {
  /**
   * 该 hunk 的行序列。
   */
  lines: DiffLine[];
  /**
   * 上下文前的新文件起始行（1-based；hunk 无 insert/equal 行时等于删除点）。
   */
  new_start: number;
  /**
   * 上下文前的旧文件起始行（1-based；hunk 无 delete/equal 行时等于插入点）。
   */
  old_start: number;
}
/**
 * diff 中的一行。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "DiffLine".
 */
export interface DiffLine {
  /**
   * 行类别。
   */
  kind: "equal" | "delete" | "insert";
  /**
   * 新文件中的行号（1-based）。
   */
  new_no?: number | null;
  /**
   * 旧文件中的行号（1-based）。
   */
  old_no?: number | null;
  /**
   * 行内容（不含行尾换行）。
   */
  text: string;
}
/**
 * 空结果：序列化为 `{}`。
 *
 * 不用 `null` 表达「无结果」：`null` 与「字段缺失」「结构错误」在前端难以区分，
 * 空对象则能直接反序列化成零字段结构体。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "Empty".
 */
export interface Empty {}
/**
 * `ping` 的参数：空对象。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "EmptyParams".
 */
export interface EmptyParams {}
/**
 * `fs/create_dir` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsCreateDirParams".
 */
export interface FsCreateDirParams {
  /**
   * 新目录名：单段名字，不接受路径分隔符与 `..`。
   */
  name: string;
  /**
   * 父目录：绝对路径或以 `~` 开头，必须已存在。
   */
  parent: string;
}
/**
 * `fs/create_dir` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsCreateDirResult".
 */
export interface FsCreateDirResult {
  /**
   * 新目录的绝对路径。
   */
  path: string;
}
/**
 * `fs/create_file` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsCreateFileParams".
 */
export interface FsCreateFileParams {
  /**
   * 新文件名：单段名字，不接受路径分隔符与 `..`。
   */
  name: string;
  /**
   * 父目录：绝对路径或以 `~` 开头，必须已存在。
   */
  parent: string;
}
/**
 * `fs/create_file` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsCreateFileResult".
 */
export interface FsCreateFileResult {
  /**
   * 新文件的绝对路径。
   */
  path: string;
}
/**
 * `fs/delete` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsDeleteParams".
 */
export interface FsDeleteParams {
  /**
   * 绝对路径或以 `~` 开头。
   */
  path: string;
}
/**
 * 一个目录项。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsDirEntry".
 */
export interface FsDirEntry {
  /**
   * 目录下有 `.git`。
   */
  git: boolean;
  /**
   * 条目类型。
   */
  kind: "dir" | "file";
  /**
   * 修改时间（epoch 毫秒）；取不到时为 `None`。
   */
  modified_ms?: number | null;
  /**
   * 条目名。
   */
  name: string;
  /**
   * 绝对路径。
   */
  path: string;
  /**
   * 字节数；仅文件有值。
   */
  size?: number | null;
  /**
   * 本身是符号链接。
   */
  symlink?: boolean;
}
/**
 * `fs/list_dirs` 的单项结果；`result` 与 `error` 互斥。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsListDirBatchItem".
 */
export interface FsListDirBatchItem {
  error?: string | null;
  /**
   * 回显请求路径。
   */
  path: string;
  result?: FsListDirResult | null;
}
/**
 * `fs/list_dir` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsListDirResult".
 */
export interface FsListDirResult {
  /**
   * 目录项：目录在前、文件在后，各自按名称（不区分大小写）排序。
   */
  entries: FsDirEntry[];
  /**
   * 用户主目录；取不到时为 `None`。
   */
  home?: string | null;
  /**
   * 上级目录；已经是根时为 `None`。
   */
  parent?: string | null;
  /**
   * 规范化后的绝对路径。
   */
  path: string;
  /**
   * 超过 [`FS_LIST_DIR_MAX_ENTRIES`] 被截断。
   */
  truncated: boolean;
}
/**
 * `fs/list_dir` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsListDirParams".
 */
export interface FsListDirParams {
  /**
   * 是否同时列出文件（目录在前、文件在后）。
   */
  include_files?: boolean;
  /**
   * 绝对路径或以 `~` 开头；`None` 取 core 的当前目录。
   */
  path?: string | null;
  /**
   * 是否包含以 `.` 开头的目录。
   */
  show_hidden?: boolean;
}
/**
 * `fs/list_dirs` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsListDirsParams".
 */
export interface FsListDirsParams {
  /**
   * 是否同时列出文件（目录在前、文件在后）。
   */
  include_files?: boolean;
  /**
   * 待列举目录路径（绝对路径或以 `~` 开头），上限 [`FS_BATCH_MAX_ITEMS`]。
   */
  paths: string[];
  /**
   * 是否包含以 `.` 开头的条目。
   */
  show_hidden?: boolean;
}
/**
 * `fs/list_dirs` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsListDirsResult".
 */
export interface FsListDirsResult {
  /**
   * 与请求 `paths` 顺序逐项对齐。
   */
  items: FsListDirBatchItem[];
}
/**
 * `fs/read_file` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsReadFileParams".
 */
export interface FsReadFileParams {
  /**
   * 最多读取的字节数；缺省 [`FS_READ_FILE_DEFAULT_MAX_BYTES`]，
   * 上限 [`FS_READ_FILE_MAX_BYTES`]。
   */
  max_bytes?: number | null;
  /**
   * 绝对路径或以 `~` 开头。
   */
  path: string;
}
/**
 * `fs/read_file` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsReadFileResult".
 */
export interface FsReadFileResult {
  /**
   * UTF-8 正文；`encoding == "binary"` 时为 `None`。
   */
  content?: string | null;
  /**
   * 内容编码判定。
   */
  encoding: "utf8" | "binary";
  /**
   * 修改时间（epoch 毫秒）；取不到时为 `None`。
   */
  modified_ms?: number | null;
  /**
   * 规范化后的绝对路径。
   */
  path: string;
  /**
   * 文件实际字节数（不受 `max_bytes` 截断影响）。
   */
  size: number;
  /**
   * 文件超过 `max_bytes`，只回了头部（在字符边界截断）。
   */
  truncated: boolean;
}
/**
 * `fs/rename` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsRenameParams".
 */
export interface FsRenameParams {
  /**
   * 源路径：绝对路径或以 `~` 开头。
   */
  from: string;
  /**
   * 目标路径：绝对路径或以 `~` 开头；已存在时报错。
   */
  to: string;
}
/**
 * `fs/rename` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsRenameResult".
 */
export interface FsRenameResult {
  /**
   * 目标的规范化绝对路径。
   */
  path: string;
}
/**
 * `fs/stat` 的单项结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsStatItem".
 */
export interface FsStatItem {
  /**
   * 失败原因；不存在或无权限时填充。
   */
  error?: string | null;
  /**
   * 修改时间（epoch 毫秒）。
   */
  modified_ms?: number | null;
  /**
   * 回显请求路径。
   */
  path: string;
  /**
   * 文件大小（仅成功时有值）。
   */
  size?: number | null;
}
/**
 * `fs/stat` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsStatParams".
 */
export interface FsStatParams {
  /**
   * 待探测路径（绝对路径或以 `~` 开头），上限 [`FS_BATCH_MAX_ITEMS`]。
   */
  paths: string[];
}
/**
 * `fs/stat` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsStatResult".
 */
export interface FsStatResult {
  /**
   * 与请求 `paths` 顺序逐项对齐。
   */
  items: FsStatItem[];
}
/**
 * `fs/write_file` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsWriteFileParams".
 */
export interface FsWriteFileParams {
  /**
   * 新内容（UTF-8）。
   */
  content: string;
  /**
   * 乐观锁：给定时要求磁盘当前 mtime 相等，否则回 `-32016`。
   */
  expected_modified_ms?: number | null;
  /**
   * 绝对路径或以 `~` 开头；必须是已存在的普通文件。
   */
  path: string;
}
/**
 * `fs/write_file` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "FsWriteFileResult".
 */
export interface FsWriteFileResult {
  /**
   * 写入后的修改时间（epoch 毫秒）。
   */
  modified_ms?: number | null;
  /**
   * 规范化后的绝对路径。
   */
  path: string;
  /**
   * 写入后的字节数。
   */
  size: number;
}
/**
 * 本地分支条目。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "GitBranchEntry".
 */
export interface GitBranchEntry {
  /**
   * 是否为当前 worktree 正在检出的分支。
   */
  current: boolean;
  /**
   * 本地分支短名（如 `master`、`feat/git-switch`）。
   */
  name: string;
  /**
   * 关联的上游分支短名（如 `origin/master`）。
   */
  upstream?: string | null;
  /**
   * 若已被其他 git worktree 检出，返回该 worktree 的路径；当前 worktree 为 `None`。
   */
  worktree_path?: string | null;
}
/**
 * 远程跟踪分支条目。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "GitRemoteBranchEntry".
 */
export interface GitRemoteBranchEntry {
  /**
   * 去掉远程前缀后的分支名（如 `feat-x`）。
   */
  branch: string;
  /**
   * 本地是否已存在同名分支。
   */
  has_local: boolean;
  /**
   * 远程引用短名（如 `origin/feat-x`）。
   */
  name: string;
  /**
   * 远程名（如 `origin`）。
   */
  remote: string;
}
/**
 * 工作区 Git 脏状态计数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "GitWorktreeStatus".
 */
export interface GitWorktreeStatus {
  /**
   * 未解决冲突（unmerged）的条目数。
   */
  conflicted: number;
  /**
   * 已暂存（index）的变更条目数。
   */
  staged: number;
  /**
   * 工作区未暂存的已跟踪变更条目数。
   */
  unstaged: number;
  /**
   * 未跟踪文件/目录条目数。
   */
  untracked: number;
}
/**
 * 机器可路由 + 人类可读的 blocked 原因。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "GoalBlockReason".
 */
export interface GoalBlockReason {
  /**
   * 稳定分类码（如 `model-reported`），lower-kebab-case。
   */
  code: string;
  /**
   * 给人与模型看的说明。
   */
  message: string;
}
/**
 * 一轮 goal 续跑的持久化标记：写进该轮用户消息条目，回放时按它累计
 * `GoalView::rounds_started`。与 [`crate::methods::agent::AgentMessageMeta`] 同层，
 * 标注该条用户消息由内核自动触发。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "GoalRoundMeta".
 */
export interface GoalRoundMeta {
  /**
   * 本轮归属的目标 ID（CAS 身份的一半）。
   */
  goal_id: string;
  /**
   * 预约本轮时的目标 revision；目标被编辑后旧轮即失效。
   */
  revision: number;
  /**
   * 本轮序号（从 1 起；无上限，只作展示与门槛判定）。
   */
  round: number;
}
/**
 * 当前目标投影：持久快照 + 回放计数 + 进程内 armed。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "GoalView".
 */
export interface GoalView {
  /**
   * 本进程是否允许自动续跑；不落库，会话重新加载后恒为 `false`。
   */
  armed: boolean;
  /**
   * 仅 `phase == blocked` 时存在。
   */
  blocked_reason?: GoalBlockReason | null;
  created_at_ms: number;
  /**
   * 目标 ID（同一会话内不复用）。
   */
  id: string;
  /**
   * 目标原文。
   */
  objective: string;
  phase: GoalPhase;
  /**
   * 乐观锁修订号：每次变更 +1；`update_goal` / RPC 写操作按它做 CAS。
   */
  revision: number;
  /**
   * 已落库的 goal round 数；不设上限。
   */
  rounds_started: number;
  updated_at_ms: number;
}
/**
 * 一条已拍板的访谈/计划决策短签（供前端单行决策面包屑展示）。
 *
 * `topic` 与 `value` 严格为 1–2 个词的凝练短签（如 `Storage` / `SQLite`），
 * 绝不放完整句子；完整原问题与原回答保存在 `question` / `answer` 中供悬停或展开查阅。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "GrillDecision".
 */
export interface GrillDecision {
  /**
   * 完整用户回答正文。
   */
  answer?: string;
  /**
   * 对应 `ask` 问题 ID，作为去重与后续凝练回填的键。
   */
  id: string;
  /**
   * 完整原问题正文。
   */
  question?: string;
  /**
   * 1–2 词主题短签。
   */
  topic: string;
  /**
   * 1–2 词结论短签。
   */
  value: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "HistoryChildPreview".
 */
export interface HistoryChildPreview {
  deferred: boolean;
  preview: TranscriptChildCall;
  /**
   * 结果正文被省略时的计数；预览文本不能再用于统计。
   */
  stat?: HistoryResultStat | null;
}
/**
 * 轻量展示用参数、结果和补丁，不应作为全文复制。
 */
export interface TranscriptChildCall {
  arguments: string;
  /**
   * edit/write 的结构化 diff；旧会话日志没有此字段。
   */
  diff?: ToolDiff | null;
  /**
   * 界面展示用的结果原文（保留终端着色等控制序列）；`None` 表示与 `result` 相同。
   */
  display?: string | null;
  duration_ms?: number | null;
  id: string;
  name: string;
  parent_tool_call_id: string;
  result: string;
  status: ToolStatus;
}
/**
 * 一次文件变更的结构化 diff。
 *
 * 通常只含一个文件；`edit` 同时携带 `move` 时是两个（源 + 目标）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolDiff".
 */
export interface ToolDiff {
  /**
   * 涉及的文件，按变更顺序排列。
   */
  files: ToolFileDiff[];
  /**
   * 变更超出上限被截断时为 `true`；此时 hunks 只覆盖前缀。
   */
  truncated: boolean;
}
/**
 * 单个文件的 diff。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolFileDiff".
 */
export interface ToolFileDiff {
  /**
   * 连续变更段（含上下文行），按文件顺序排列。
   */
  hunks: DiffHunk[];
  /**
   * 目标文件路径（绝对路径）。
   */
  path: string;
}
/**
 * 一条 transcript 条目。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TranscriptEntry".
 */
export interface TranscriptEntry {
  /**
   * 代理间消息的来源元信息；`None` 表示本地输入。
   */
  agent?: AgentMessageMeta | null;
  /**
   * 子代理交付的完整结果；仅供展示，不重复进入模型上下文。
   */
  agent_result?: AgentResultMeta | null;
  /**
   * 记录时间的 UNIX 毫秒时间戳。
   */
  at_ms: number;
  /**
   * 用户手动执行的命令；与 agent 工具调用区分，并控制模型可见性。
   */
  bash?: BashCommand | null;
  /**
   * 压缩 checkpoint 的展示投影，message 为空 Custom 消息。
   */
  compaction?: CompactionInfo | null;
  /**
   * 疑似降智/上游路由异常提醒的展示投影，message 为空 Custom 消息，不进入模型上下文。
   */
  degradation?: DegradationNoticeInfo | null;
  /**
   * 进程内保留的提示失败报错正文；不写入 JSONL 日志，也不进入模型上下文，供同进程回放与切换会话展示。
   */
  error?: string | null;
  /**
   * 提示失败终态的脱敏诊断元数据；随 JSONL 持久化，仅供展示与排查，不进入模型上下文。
   */
  failure?: PromptFailure | null;
  /**
   * 该消息对应的结束原因；用于回放时区分正常收尾（含 `EndTurn` 工具）与异常中断。
   * 空 `Custom` 消息携带此字段时是提示级终态记录，只供展示，不进入模型上下文。
   */
  finish_reason?: FinishReason | null;
  /**
   * goal 续跑轮的来源元信息；`None` 表示非续跑消息。
   */
  goal_round?: GoalRoundMeta | null;
  /**
   * 条目 ID，由 core 生成。
   */
  id: string;
  /**
   * 已送达模型的任务通知的任务快照；`None` 表示非任务通知消息。
   *
   * 消息本身是 `Role::Custom` 的送达原文，参与模型上下文；这个字段只给
   * 前端把投递渲染成卡片用。
   */
  job_notice?: JobInfo | null;
  message: Message1;
  /**
   * 批准计划时注入的正文或执行指令，不属于手动输入。
   */
  plan_execution?: boolean;
  /**
   * 新会话以已批准计划开场时，执行指令显示为只读气泡；原地执行仍沿用计划卡。
   */
  plan_execution_start?: boolean;
  /**
   * 运行时提醒的来源标记；`None` 表示普通对话消息。
   */
  reminder?: ReminderStamp | null;
  /**
   * 模型响应的展示元信息；其它消息与旧会话日志没有此字段。
   */
  response?: ResponseMeta | null;
  /**
   * 蜂群调度器的系统唤醒元信息；`None` 表示非蜂群唤醒消息。
   *
   * 消息本身以 `Role::Custom` 落库并参与模型上下文，前端据此渲染为紧凑活动行。
   */
  swarm_wake?: SwarmWakeMeta | null;
  /**
   * 该消息对应的工具执行状态；`None` 表示与工具无关。
   */
  tool?: ToolExecution | null;
}
/**
 * 提示终态的脱敏诊断字段；只接受有限枚举与数值，不接受异常原文或请求内容。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PromptFailure".
 */
export interface PromptFailure {
  /**
   * 含首次请求；未进入请求阶段时不填。
   */
  attempts?: number | null;
  category: FailureCategory;
  http_status?: number | null;
  phase: FailurePhase;
  /**
   * 表示根因是否允许重新尝试，不代表本轮还剩自动重试预算。
   */
  retryable?: boolean | null;
}
/**
 * 一个任务的快照。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "JobInfo".
 */
export interface JobInfo {
  command: string;
  /**
   * 模型给 bash 调用写的一句话说明。
   */
  description?: string | null;
  /**
   * 结束时的总耗时；运行中为 `None`。
   */
  duration_ms?: number | null;
  /**
   * 仅 `exited` 时可能有值；被信号杀死时为 `None`。
   */
  exit_code?: number | null;
  job_id: string;
  lifecycle: JobLifecycle;
  /**
   * 完整日志的 `artifact://jobs/...` URI。
   */
  log_uri: string;
  origin: JobOrigin;
  /**
   * 输出超过日志上限，中段被丢弃（保留开头与结尾）。
   */
  output_elided: boolean;
  /**
   * 仅非主动停止且非超时的信号终止时有值（规范信号名如 `"SIGTERM"`、`"SIGKILL"`）。
   */
  signal?: string | null;
  /**
   * 连续无输出或重复输出达到 `tools.bash.stall_after_secs`，任务可能停滞。
   */
  stalled: boolean;
  started_at_ms: number;
  status: JobStatus;
  /**
   * 发起它的 bash 工具调用；前端用它把任务挂到对应的工具卡片上。
   */
  tool_call_id: string;
}
/**
 * 一条对话消息。
 *
 * 角色与内容块合法组合（编码器在历史完整性校验中强制执行）：
 *
 * | 角色 | 允许的内容块 |
 * |---|---|
 * | `System` / `Developer` | `Text` |
 * | `User` | `Text`、`Image`、`Media` |
 * | `Assistant` | `Text`、`Reasoning`、`ToolCall` |
 * | `Tool` | 恰好一个 `ToolResult` |
 * | `Custom` | `Text` |
 */
export interface Message1 {
  /**
   * 内容块，顺序即线上顺序（Anthropic 下与线上块顺序一致）。
   */
  content: ContentPart[];
  /**
   * 消息角色。
   */
  role: "System" | "Developer" | "User" | "Assistant" | "Tool" | "Custom";
}
/**
 * 挂在一条 `Custom` 消息上的提醒标记。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ReminderStamp".
 */
export interface ReminderStamp {
  /**
   * 本条消息合并了哪些条目。
   */
  items: ReminderItem[];
}
/**
 * 一条运行时提醒里的一条目。
 *
 * 只记摘要不记正文：正文就是消息本身，摘要只用来判断「这个条目是否已经在历史里」。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ReminderItem".
 */
export interface ReminderItem {
  /**
   * 该条目正文的摘要；正文变了才重新注入。
   */
  digest: string;
  /**
   * 稳定条目键，例如 `sandbox`、`mode`、`mcp-index`。
   */
  key: string;
}
/**
 * 一次模型响应的展示元信息。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResponseMeta".
 */
export interface ResponseMeta {
  /**
   * 与 message.content 对齐的稳定展示 ID，覆盖正文、思考和工具预览；其他部分为空，旧日志无此字段。
   */
  block_ids?: (string | null)[];
  /**
   * 生成该响应的模型选择器（`provider/model[:level]`）。
   */
  model: string;
  /**
   * 本次响应思考阶段总耗时（毫秒）；无思考内容或旧会话日志为 `None`。
   */
  reasoning_duration_ms?: number | null;
  /**
   * 本次响应上游报告的思考 token 数（存在思考内容且非零时记录）；无思考或旧会话日志为 `None`。
   */
  reasoning_tokens?: number | null;
  /**
   * 各正文段的流式时间窗，与 `message` 中的 Text 部分按序一一对应。
   */
  text_spans?: TextSpan[];
}
/**
 * 一段 assistant 正文从首个到末个流式增量的墙钟时间窗。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TextSpan".
 */
export interface TextSpan {
  /**
   * 末个增量到达的 UNIX 毫秒时间戳。
   */
  end_ms: number;
  /**
   * 首个增量到达的 UNIX 毫秒时间戳。
   */
  start_ms: number;
}
/**
 * 蜂群唤醒消息的结构化元信息；随 transcript 持久化并用于模型包装与前端活动行展示。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmWakeMeta".
 */
export interface SwarmWakeMeta {
  /**
   * 唤醒时刻消息板的最新帖序号；`board` 类型必填，便于前端跳转对应帖。
   */
  head?: number | null;
  kind: SwarmWakeKind;
  swarm_id: string;
}
/**
 * 一次工具执行的终态。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolExecution".
 */
export interface ToolExecution {
  approval?: ApprovalSummary | null;
  /**
   * 工具产出的结构化 diff；随 transcript 持久化，历史回放据此显示改动。
   */
  diff?: ToolDiff | null;
  /**
   * 界面展示用的结果原文（保留终端着色等控制序列）；模型看到的是消息里清理后的结果。
   * `None` 表示两者相同。
   */
  display?: string | null;
  /**
   * 执行耗时毫秒；`None` 表示不计时（拒绝、取消等）。
   */
  duration_ms?: number | null;
  /**
   * 工具执行终态。
   */
  status: "completed" | "error" | "denied" | "cancelled";
  /**
   * 对应的 [`crate::ToolCall::id`]。
   */
  tool_call_id: string;
}
/**
 * PTC 中由 JavaScript 发起的嵌套工具调用。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TranscriptChildCall".
 */
export interface TranscriptChildCall1 {
  arguments: string;
  /**
   * edit/write 的结构化 diff；旧会话日志没有此字段。
   */
  diff?: ToolDiff | null;
  /**
   * 界面展示用的结果原文（保留终端着色等控制序列）；`None` 表示与 `result` 相同。
   */
  display?: string | null;
  duration_ms?: number | null;
  id: string;
  name: string;
  parent_tool_call_id: string;
  result: string;
  status: ToolStatus;
}
/**
 * `initialize` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "InitializeParams".
 */
export interface InitializeParams {
  capabilities?: ClientCapabilities1;
  client: ClientInfo1;
  /**
   * 前端界面语言（BCP 47，如 `zh-CN`、`en-US`）。配置 `language = "auto"` 时 core
   * 的用户面文案跟随它（`zh*` 为中文，其余英文）；缺省按 core 进程环境变量探测。
   */
  locale?: string | null;
  /**
   * 前端声明的协议版本，形状 `major.minor`；major 参与协商。
   */
  protocol_version: string;
  /**
   * 只有能展示启动建议的交互前端才申请，后台连接不消耗首次展示机会。
   */
  request_startup_tip?: boolean;
}
/**
 * 前端能力。
 *
 * `permission_requests = false` 表示这个前端弹不出权限询问（如无交互的 `webui`
 * 后台任务），core 应改走自身策略而不是发反向请求。
 */
export interface ClientCapabilities1 {
  /**
   * 能否处理 [`crate::methods::ask::AskParams`] 反向请求。
   */
  ask_requests?: boolean;
  /**
   * 能否处理 [`crate::methods::permission::PermissionRequestParams`]。
   */
  permission_requests?: boolean;
}
/**
 * 前端自报家门。
 */
export interface ClientInfo1 {
  /**
   * 前端形态，约定值 `tui` / `webui` / `desktop`；其它取值自由。
   */
  frontend: string;
  /**
   * 前端程序名，如 `moc-tui`。
   */
  name: string;
  /**
   * 前端版本。
   */
  version: string;
}
/**
 * `initialize` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "InitializeResult".
 */
export interface InitializeResult {
  capabilities?: ServerCapabilities;
  /**
   * 服务端协议版本；major 与前端不一致时前端必须放弃连接。
   */
  protocol_version: string;
  server: ServerInfo;
  /**
   * 只供本次启动展示，不参与随机提示轮换。
   */
  startup_tip?: StartupTip | null;
  /**
   * 前端空闲时随机展示的一句话提示；反引号片段按代码样式渲染。老 core 不下发时为空。
   */
  tips?: string[];
}
/**
 * 服务端能力；缺省视为「无任何能力」（老 core 不报能力时前端按最小能力渲染）。
 */
export interface ServerCapabilities {
  /**
   * 是否会向前端发起 [`crate::methods::ask::AskParams`]。
   */
  ask_requests?: boolean;
  /**
   * 是否会发起 [`crate::methods::permission::PermissionRequestParams`] 反向请求。
   */
  permission_requests?: boolean;
  /**
   * 是否实现跨进程会话锁语义。
   */
  session_locking?: boolean;
  /**
   * 支持按前置任务派发的持久队列。
   */
  session_queue?: boolean;
}
/**
 * 服务端自报家门。
 */
export interface ServerInfo {
  /**
   * 程序名，如 `moc-core`。
   */
  name: string;
  /**
   * 版本。
   */
  version: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "StartupTip".
 */
export interface StartupTip {
  action: StartupTipAction;
  message: string;
}
/**
 * 工具权限确认回复载荷（经 `session/interaction_reply` 提交）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PermissionResult".
 */
export interface PermissionResult {
  /**
   * 前端选中的 `PermissionOption::id` 或其 `scopes` 内某项的 `id`。
   */
  option_id: string;
}
/**
 * 工具权限请求载荷（经 `session/update` 广播）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PermissionRequestParams".
 */
export interface PermissionRequestParams {
  /**
   * 详细内容（命令全文等）；`None` 表示无可展示的细节。
   */
  body?: string | null;
  /**
   * 是否由危险命令护栏触发；前端可据此弱化允许引导，CLI `--allow-tools` 不自动放行。
   */
  dangerous?: boolean;
  /**
   * 结构化展示详情；存在时富交互前端按自然语言、代码、路径与元信息分层渲染，
   * 缺失时回退到 `title` / `body`。
   */
  details?: PermissionDetails | null;
  /**
   * `edit` / `write` 的结构化 diff 预览（工具尚未执行，展示的是拟议变更）；
   * `None` 表示无 diff 可展示。
   */
  diff?: ToolDiff | null;
  /**
   * 可选答案；前端必须回其中一个 `id`。
   */
  options: PermissionOption[];
  /**
   * prompt ID。
   */
  prompt_id: string;
  /**
   * 本次询问的 ID；与 [`super::update::SessionUpdate::PermissionRequested`] 一致。
   */
  request_id: string;
  /**
   * 会话 ID。
   */
  session_id: string;
  /**
   * 一行标题，如「执行命令：cargo test」。
   */
  title: string;
  /**
   * 需要授权的调用 ID。
   */
  tool_call_id: string;
  /**
   * 工具名。
   */
  tool_name: string;
}
/**
 * 权限请求的结构化展示详情，使 Web 等富交互前端无需解析 `body` 纯文本。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PermissionDetails".
 */
export interface PermissionDetails {
  /**
   * 简短风险/权限分类胶囊（如「删除动态/未知路径」或目标权限模式）。
   */
  category?: string | null;
  /**
   * 待执行命令全文；存在时前端以独立等宽代码卡呈现。
   */
  command?: string | null;
  /**
   * 精炼主标题（不含括号分类与命令片段，由 `category` 与 `command` 独立呈现）。
   */
  heading?: string | null;
  /**
   * 命中的危险子句片段，用于在 `command` 内局部高亮。
   */
  highlight?: string | null;
  /**
   * 补充附注（如生效后的权限约束说明）。
   */
  note?: string | null;
  /**
   * 涉及的越界文件路径列表。
   */
  paths?: string[];
  /**
   * 规则来源或策略标识（如 `safety_guard:posix_rm`），按低优先级元信息展示。
   */
  source?: string | null;
  /**
   * 面向人类的自然语言说明（风险原因或申请理由）。
   */
  summary?: string | null;
}
/**
 * 一个可选答案。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PermissionOption".
 */
export interface PermissionOption {
  /**
   * 选项 ID，由 core 定义（如 `allow_once`）。
   */
  id: string;
  /**
   * 选项语义分类，前端可据此决定默认高亮与颜色。
   */
  kind: "allow_once" | "allow_session" | "reject_once";
  /**
   * 展示文案。
   */
  label: string;
  /**
   * 本选项支持交互调节的范围阶梯（按从窄到宽排列，首项为默认）；
   * 非富交互前端可忽略，直接按 `id` / `label` 回传最窄安全档。
   */
  scopes?: PermissionScope[];
}
/**
 * 会话级授权的一个细粒度范围档位；由 core 按语义预计算，前端直接展示并回传 `id`。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PermissionScope".
 */
export interface PermissionScope {
  /**
   * 关联的会话范围 ID；便于富交互前端将“永久允许”快捷项绑定到当前锁定档位。
   */
  for_scope_id?: string | null;
  /**
   * 预览或锁定本档位时应在宿主文本中高亮的区间。
   */
  highlight?: PermissionTextSpan | null;
  /**
   * 选中该范围时作为 `PermissionResult::option_id` 回传的 ID。
   */
  id: string;
  /**
   * 按钮与范围列表展示的明确文案（写明真实生效规则）。
   */
  label: string;
  /**
   * 持久化保存目标；`None` 表示仅当前会话有效，`Some(scope)` 表示同步写入配置文件。
   */
  persist?: ConfigScope | null;
  /**
   * 持久化写入配置的具体规则原文（如 `/tmp`、`git push`），供前端清晰展示。
   */
  persist_rule?: string | null;
  /**
   * 简短规则摘要（如 `/tmp/*`、`git push *`），供菜单与提示展示完整规则。
   */
  summary?: string | null;
  /**
   * 高亮与可点击触发区所在的宿主文本；缺失时仅在菜单/方向键中可选。
   */
  target?: PermissionSpanTarget | null;
  /**
   * 宿主文本中可悬停预览、点击锁定本档位的片段区间。
   */
  trigger?: PermissionTextSpan | null;
}
/**
 * 基于 Unicode 标量值（`char`）计数的左闭右开文本区间。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PermissionTextSpan".
 */
export interface PermissionTextSpan {
  /**
   * 结束字符下标（不含）。
   */
  end: number;
  /**
   * 起始字符下标（含）。
   */
  start: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "JobListParams".
 */
export interface JobListParams {
  session_id: string;
  /**
   * 为每个未结束的任务附带最后 N 行输出；省略时 `outputs` 为空。
   */
  tail_lines?: number | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "JobListResult".
 */
export interface JobListResult {
  /**
   * 运行中与最近结束的任务，按 `job_id` 升序。
   */
  jobs: JobInfo[];
  /**
   * `tail_lines` 非空时各未结束任务的末尾输出（`job_id` → 文本），
   * 读取失败的任务不出现。
   */
  outputs?: {
    [k: string]: string;
  };
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "JobOutputParams".
 */
export interface JobOutputParams {
  job_id: string;
  session_id: string;
  /**
   * 返回最后几行；默认 200，上限 2000。
   */
  tail_lines?: number | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "JobOutputResult".
 */
export interface JobOutputResult {
  job: JobInfo;
  text: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "JobResult".
 */
export interface JobResult {
  job: JobInfo;
}
/**
 * `job/kill` / `job/background` 共用的定位参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "JobTarget".
 */
export interface JobTarget {
  job_id: string;
  session_id: string;
}
/**
 * 尚未提交的正文或思考块；delta 中保存该块的累计全文，不合并不同身份的块。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "LiveAssistantBlock".
 */
export interface LiveAssistantBlock {
  delta: AssistantDelta;
  id: string;
  sequence: number;
}
/**
 * 正在进行中的循环护栏或慢请求提示。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "LiveGuardNotice".
 */
export interface LiveGuardNotice {
  message: string;
  terminal: boolean;
  transient?: boolean;
}
/**
 * 正在执行的主操作投影（用于 `session/attach` 恢复未落库状态）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "LiveOperationSnapshot".
 */
export interface LiveOperationSnapshot {
  active_tools?: LiveToolSnapshot[];
  compacting?: boolean;
  /**
   * 自动收回异步交接时等待的 Sidekick；显式等待仍走工具进度。
   */
  fusion_wait?: string | null;
  guard_notice?: LiveGuardNotice | null;
  kind: OperationKind;
  mcp_connecting?: string[];
  model?: string | null;
  operation_id: string;
  /**
   * 带稳定身份的未提交块，按首次出现顺序排列。
   */
  pending_blocks?: LiveAssistantBlock[];
  pending_reasoning?: string;
  pending_text?: string;
  /**
   * 当前轮持续推理截止时间（RFC 3339）。
   */
  persistent_deadline?: string | null;
  persistent_local?: boolean;
  phase: OperationPhase;
  prompt_id?: string | null;
  provider_wait?: LiveProviderWait | null;
  reasoning_started_at_ms?: number | null;
  retry_notice?: LiveRetryNotice | null;
  started_at_ms: number;
  user_entry_id?: string | null;
}
/**
 * 尚未落库或正在运行中的工具调用快照（含流式预览与进度行）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "LiveToolSnapshot".
 */
export interface LiveToolSnapshot {
  arguments: string;
  batch_id?: string | null;
  name: string;
  parent_tool_call_id?: string | null;
  preview?: ToolPreviewContent | null;
  preview_id?: string | null;
  progress?: ToolProgressRow[];
  /**
   * 首次出现的会话事件序号，用于与未提交正文/思考按原顺序恢复。
   */
  sequence?: number;
  started_at_ms?: number | null;
  status: LiveToolStatus;
  tool_call_id: string;
}
/**
 * 已解码的临时工具预览；正文与元数据有界，不代表工具已经执行。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolPreviewContent".
 */
export interface ToolPreviewContent {
  body: string;
  /**
   * `execute` 脚本里增量解析出的计划子工具调用（按最小渲染单位逐条产出）。
   */
  calls?: ToolPreviewCall[];
  /**
   * `write` / `edit` 按完整行增量投影出的结构化 diff 预览。
   */
  diff?: ToolDiff | null;
  /**
   * `spawn_agent` / `yield` / `message_agent` 等按完整行增量产出的文本块。
   */
  entries?: ToolPreviewEntry[];
  language?: string | null;
  summary: string;
  target: string;
  /**
   * `todo` 增量解析出的已完成任务条目快照。
   */
  todos?: TodoPhase[];
  truncated: boolean;
}
/**
 * `execute` 脚本流式解析出的单个子工具调用预览（非递归，PTC 不允许嵌套 `execute`）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolPreviewCall".
 */
export interface ToolPreviewCall {
  /**
   * 从静态字面量参数归一化的有效 JSON 对象字符串（仅含已闭合字段）。
   */
  arguments?: string;
  /**
   * 子调用自身已就绪的正文（如 `bash` 的 `command`）。
   */
  body?: string;
  /**
   * 该子调用的调用括号 `)` 是否已闭合；未闭合说明其长正文仍在流式生成。
   */
  complete?: boolean;
  /**
   * 子调用的增量结构化 diff（`write` / `edit`）。
   */
  diff?: ToolDiff | null;
  /**
   * 子调用的增量文本块（`spawn_agent` / `yield` / `message_agent`）。
   */
  entries?: ToolPreviewEntry[];
  /**
   * 子工具名（如 `read`、`grep`、`edit`、`write`、`bash`、`mcp__...`）。
   */
  name: string;
  /**
   * 子调用自身的摘要（如 `bash` 的 `description`）。
   */
  summary?: string;
  /**
   * 子调用自身的可视目标（与 [`ToolPreviewContent::target`] 同口径）。
   */
  target?: string;
  /**
   * 子调用的增量任务条目（`todo`）。
   */
  todos?: TodoPhase[];
}
/**
 * 流式预览里的命名文本块（用于 `spawn_agent` 任务、`yield` 报告、`message_agent` 消息等）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolPreviewEntry".
 */
export interface ToolPreviewEntry {
  /**
   * 块标题（可为空，由前端按工具名回退默认标签）。
   */
  label?: string;
  /**
   * 已达到最小渲染单位（完整行或闭合字符串）的正文。
   */
  text: string;
}
/**
 * 一个 todo 阶段。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TodoPhase".
 */
export interface TodoPhase {
  items: TodoItem[];
  phase: string;
}
/**
 * 一个 todo 任务。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TodoItem".
 */
export interface TodoItem {
  reason?: string | null;
  status: TodoStatus;
  task: string;
}
/**
 * 运行中 `wait_agent` 的进度行（`session/update` 的 `tool_progress` 使用）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolProgressRow".
 */
export interface ToolProgressRow {
  /**
   * 最近一次工具调用的一行摘要（工具名 + 关键参数首行）；仅在代理运行期间提供。
   */
  activity?: string | null;
  agent_id: string;
  /**
   * 是否正在由内核自动探测恢复。
   */
  auto_recovering?: boolean;
  /**
   * 自进入当前运行起的毫秒数；非运行状态为 0（渲染时不显示）。
   */
  elapsed_ms: number;
  /**
   * 自动探测恢复时的预计下次尝试 UNIX 毫秒时间戳。
   */
  retry_at_ms?: number | null;
  status: AgentStatus;
  /**
   * 处于 `Suspended` 状态时的结构化原因。
   */
  suspend_reason?: SuspendReasonKind | null;
  title: string;
}
/**
 * 正在供应商调度门禁中排队等待许可的运行态快照。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "LiveProviderWait".
 */
export interface LiveProviderWait {
  at_ms: number;
  /**
   * 当前在飞请求数（并发/探活排队态有效）。
   */
  in_flight?: number | null;
  kind: ProviderWaitKind;
  /**
   * 当前有效并发上限（并发/探活排队态有效）。
   */
  limit?: number | null;
  /**
   * 供不支持结构化渲染的前端直接展示的精简说明。
   */
  message: string;
  provider: string;
  /**
   * 预计剩余等待毫秒数（冷却态有效）。
   */
  wait_ms?: number | null;
}
/**
 * 正在执行的模型请求自动重试倒计时快照。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "LiveRetryNotice".
 */
export interface LiveRetryNotice {
  at_ms: number;
  attempt?: number | null;
  max_attempts?: number | null;
  message: string;
  reason?: string | null;
  retry_in_ms: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "McpListParams".
 */
export interface McpListParams {
  /**
   * 显式工作目录（草稿会话或会话前查询）；与 `session_id` 都缺省时使用 core 启动目录。
   */
  cwd?: string | null;
  /**
   * 会话 ID；非空时使用该会话的 cwd。
   */
  session_id?: string | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "McpReconnectParams".
 */
export interface McpReconnectParams {
  /**
   * 显式工作目录；与 `session_id` 都缺省时使用 core 启动目录。
   */
  cwd?: string | null;
  /**
   * 指定重连的 server 名；`None` 重连该目录全部已启用的 server。
   */
  server?: string | null;
  /**
   * 会话 ID；非空时使用该会话的 cwd。
   */
  session_id?: string | null;
}
/**
 * 单个 MCP server 的对外状态摘要。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "McpServerInfo".
 */
export interface McpServerInfo {
  /**
   * 当前中断内的连续失败次数（仅 `reconnecting` 时非零）。
   */
  attempts?: number;
  /**
   * 最近一次连接失败、超时或协议错误原因。
   */
  error?: string | null;
  name: string;
  phase: McpServerPhase;
  /**
   * stdio 子进程最近的 stderr 行（有界环形缓冲）。
   */
  recent_stderr?: string[];
  /**
   * 当前握手尝试开始的 UNIX 毫秒时间戳；前端据此本地计算已耗时。
   */
  started_at_ms?: number | null;
  /**
   * 命令摘要或端点 URL。
   */
  target: string;
  /**
   * 已发现的工具数（仅 `connected` 时有值）。
   */
  tool_count?: number;
  /**
   * 传输方式：`stdio` 或 `http`。
   */
  transport: string;
}
/**
 * 一个工作目录的 MCP 全量状态快照；`mcp/list`、`mcp/reconnect` 与 `mcp/status_updated` 共用。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "McpStatusSnapshot".
 */
export interface McpStatusSnapshot {
  /**
   * 配置文件解析失败时的诊断；非空时不阻断其它会话能力。
   */
  config_error?: string | null;
  /**
   * 规范化后的项目目录。
   */
  cwd: string;
  /**
   * 各 server 的状态（按名称排序）。
   */
  servers?: McpServerInfo[];
}
/**
 * 一次模型切换检查出的容量缺口。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ModelSwitchOverflow".
 */
export interface ModelSwitchOverflow {
  /**
   * 目标模型的上下文窗口。
   */
  context_window: number;
  /**
   * 压缩后的目标占用。
   */
  target_tokens: number;
  /**
   * 目标模型的压缩触发线。
   */
  threshold: number;
  /**
   * 当前上下文按目标模型口径的估算 token 数。
   */
  tokens: number;
}
/**
 * 一个模型在当前会话中的累计用量。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ModelUsageSummary".
 */
export interface ModelUsageSummary {
  /**
   * 每次模型请求从开始到结束的耗时之和，单位为毫秒。
   */
  active_ms: number;
  /**
   * 缓存写入的输入 token；上游不提供时为 `None`。
   */
  cache_creation_input_tokens?: number | null;
  /**
   * 缓存命中的输入 token；上游不提供时为 `None`。
   */
  cached_input_tokens?: number | null;
  /**
   * 模型请求次数。
   */
  calls: number;
  /**
   * 上游失败的请求次数，含自动重试前的失败，不含用户取消。
   */
  failed_calls?: number;
  /**
   * 首 token 之后的生成总时长，单位为毫秒；只统计上报了首 token 的请求。
   */
  gen_ms?: number;
  /**
   * 输入 token 总数，包含缓存命中与缓存写入部分。
   */
  input_tokens: number;
  /**
   * 模型选择器。
   */
  model: string;
  /**
   * 输出 token 总数。
   */
  output_tokens: number;
  /**
   * 服务端按「手动配置 → 在线价格目录」解析出的模型单价（美元 / 百万 token）；
   * 使已从当前配置移除的历史模型也能准确计算费用。
   */
  pricing?: ModelPricing | null;
  /**
   * 思考 token；上游不提供时为 `None`。
   */
  reasoning_tokens?: number | null;
  /**
   * 这行用量属于会话自身还是后代会话；自身用量序列化时省略。
   */
  source?: "session" | "sidekick" | "subagent";
  /**
   * 上报了首 token 的请求数；平均 TTFT 用它做分母，失败请求与非流式请求不计入。
   */
  ttft_calls?: number;
  /**
   * 首 token 等待（TTFT）总时长，单位为毫秒；只统计上报了首 token 的请求。
   */
  ttft_ms?: number;
  /**
   * 无法判定成败的旧日志请求数。
   */
  unknown_calls?: number;
}
/**
 * 最近一次已完成操作的有限终态摘要；正文归入持久化历史或旁路投影。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "OperationOutcomeSummary".
 */
export interface OperationOutcomeSummary {
  error?: string | null;
  finish_reason?: FinishReason | null;
  finished_at_ms: number;
  kind: OperationKind;
  operation_id: string;
  phase: OperationPhase;
  prompt_id?: string | null;
}
/**
 * Core 持有的一条待处理用户交互记录。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PendingInteraction".
 */
export interface PendingInteraction {
  created_at_ms: number;
  interaction_id: string;
  operation_id: string;
  payload: InteractionPayload;
  /**
   * 挂载展示的会话 ID（主会话交互为自身；子代理交互上浮到顶层根会话）。
   */
  session_id: string;
  /**
   * 实际发起该交互的会话 ID（主会话时与 `session_id` 相同，子代理时为子代理会话 ID）。
   */
  source_session_id: string;
}
/**
 * `ping` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PingResult".
 */
export interface PingResult {
  /**
   * 服务端当前时间的 UNIX 毫秒时间戳。
   */
  server_time_ms: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanAcceptance".
 */
export interface PlanAcceptance {
  expected: string;
  line: number;
  step: string;
}
/**
 * 一条计划批注。
 *
 * 行区间定位计划源码，`quote` 标明用户在渲染后的正文中选中了哪段文字，
 * 供界面标记和模型修订时区分同一行的多条批注。`body` 保留用户意见原文，
 * 其中的 `suggestion` 围栏表示对所引源码行的替换建议。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanAnnotation".
 */
export interface PlanAnnotation {
  /**
   * 批注正文。
   */
  body: string;
  /**
   * 锚定区间结束行（1-based，含）。
   */
  end_line: number;
  /**
   * 前端生成的稳定 id。
   */
  id: string;
  /**
   * 用户选中的文本；按块级锚定时为空。
   */
  quote?: string;
  /**
   * 锚定区间起始行（1-based，含）。
   */
  start_line: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanApproval".
 */
export interface PlanApproval {
  contract: PlanContract;
  risk?: PlanReviewAction | null;
  snapshot: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanContract".
 */
export interface PlanContract {
  acceptance: PlanAcceptance[];
  decisions: GrillDecision[];
  plan_id: string;
  planning_strategy: PlanStrategy;
  recommended_execution_strategy: PlanStrategy;
  requirements: string;
  source_session_id: string;
  version: number;
}
/**
 * 在用户打开确认时冻结；重新提交或重审后，原操作失效。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanReviewAction".
 */
export interface PlanReviewAction {
  checkpoint: string;
  plan_id: string;
  review_id: string;
  round: number;
  session_id: string;
  submission: string;
  version: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanCheck".
 */
export interface PlanCheck {
  acceptance?: PlanAcceptance | null;
  basis: string;
  claim: string;
  id: string;
  impact: string;
  /**
   * 复核时提出外部依赖，只有仲裁者能将其确认为用户阻塞。
   */
  question?: string | null;
  scope: PlanCheckScope;
  source?: string | null;
  status: PlanCheckStatus;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanCheckCounts".
 */
export interface PlanCheckCounts {
  acceptance: number;
  dismissed: number;
  needs_input: number;
  pending: number;
  verified: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanCheckResult".
 */
export interface PlanCheckResult {
  evidence: string[];
  observation: string;
  status: PlanItemStatus;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanEvidence".
 */
export interface PlanEvidence {
  alternative?: string | null;
  id: string;
  kind: PlanEvidenceKind;
  method: string;
  result: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanFinding".
 */
export interface PlanFinding {
  disposition: PlanDisposition;
  end_line?: number | null;
  evidence: string;
  id: string;
  impact: string;
  problem: string;
  recommendation: string;
  severity: PlanSeverity;
  source?: string | null;
  source_line?: number | null;
  start_line?: number | null;
  title: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanImpossibility".
 */
export interface PlanImpossibility {
  alternatives: string;
  goal: string;
  proof: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanImpossible".
 */
export interface PlanImpossible {
  planner: PlanImpossibility;
  review_id: string;
  reviewer: PlanImpossibility;
}
/**
 * 会话当前已知的计划版本。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanInfo".
 */
export interface PlanInfo {
  /**
   * 用户针对这一版提交过的批注；未提交过为空。
   */
  annotations?: PlanAnnotation[];
  markdown: string;
  path: string;
  plan_id: string;
  /**
   * 本次修订基于的上一版；首次提交为 `None`。
   */
  previous_plan_id?: string | null;
  status: PlanStatus;
  title: string;
  /**
   * 审阅版本号：从 1 开始，起草中的计划为 0。
   */
  version?: number;
}
/**
 * 计划版本按创建顺序分页；游标是当前计划列表的排他上界，追加版本不移动旧下标。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanPageParams".
 */
export interface PlanPageParams {
  before?: number | null;
  /**
   * 0 表示本次不读取计划；非零值受 core 的条数和序列化字节预算限制。
   */
  max_entries: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanResearch".
 */
export interface PlanResearch {
  assignment: string;
  reports: string[];
  round: string;
  strategy: PlanStrategy;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanReview".
 */
export interface PlanReview {
  action?: PlanReviewAction | null;
  /**
   * 仅当原交接仍可继续时显示恢复入口；终止裁决和旧验证失败必须重审。
   */
  can_resume?: boolean;
  focus?: string | null;
  recovery?: PlanReviewRecovery | null;
  rounds: PlanReviewRound[];
  summary: PlanReviewSummary;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanReviewRound".
 */
export interface PlanReviewRound {
  arbitration: boolean;
  checks?: PlanCheck[];
  evidence?: PlanEvidence[];
  findings: PlanFinding[];
  limitations: string[];
  plan_id?: string | null;
  response?: string | null;
  round: number;
  summary: string;
  supplement?: PlanReviewInput | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanReviewInput".
 */
export interface PlanReviewInput {
  ids: string[];
  text: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanReviewSummary".
 */
export interface PlanReviewSummary {
  /**
   * 运行中的工具、供应商排队或重试提示，不覆盖已提交的轮次结论。
   */
  activity?: string | null;
  /**
   * 本轮审查者或仲裁者的子会话，可用 observe 订阅。
   */
  agent_id?: string | null;
  base_plan_id?: string | null;
  checks?: PlanCheckCounts | null;
  cost_microusd?: number | null;
  detail: string;
  elapsed_ms: number;
  impossible?: PlanImpossible | null;
  model: string;
  open: number;
  phase: PlanReviewPhase;
  plan_id?: string | null;
  resolved: number;
  review_id: string;
  round: number;
  started_at_ms: number;
  suggestions: number;
  tokens: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanReviewSupplement".
 */
export interface PlanReviewSupplement {
  action: PlanReviewAction;
  text: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PlanRun".
 */
export interface PlanRun {
  approval: PlanApproval;
  reason?: string | null;
  results: PlanCheckResult[];
  run_id: string;
  status: PlanRunStatus;
  strategy: PlanStrategy;
  target_session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PluginCommandInfo".
 */
export interface PluginCommandInfo {
  /**
   * 是否允许在主任务运行中执行；省略时按 `false` 处理。
   */
  available_during_task?: boolean | null;
  /**
   * 会话模式冲突标签；省略时默认包含 [`SessionConflictTag::SwarmMember`]。
   */
  conflicts?: SessionConflictTag[];
  description: string;
  /**
   * 执行语义分类；省略时按 [`CommandExecutionKind::MainOperation`] 处理。
   */
  execution?: CommandExecutionKind | null;
  name: string;
  /**
   * 可选结构化参数声明；与内置命令共用 [`CommandParamMeta`]，省略时前端按 `usage` 降级处理。
   */
  params?: CommandParamMeta[];
  /**
   * 会话正向状态前提标签；任一标签未满足时不可执行。
   */
  requires?: SessionRequirementTag[];
  usage?: string;
}
/**
 * 一个插件的可见状态。`error` 非空表示它加载失败或已在本进程内被禁用。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PluginInfo".
 */
export interface PluginInfo {
  commands?: PluginCommandInfo[];
  description?: string | null;
  dir: string;
  error?: string | null;
  name: string;
  /**
   * 发现来源（项目/用户/配置目录）。
   */
  source: string;
  tools?: PluginToolInfo[];
  version?: string | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PluginToolInfo".
 */
export interface PluginToolInfo {
  description: string;
  /**
   * 该工具可见的执行模式（`default`/`ask`/`plan`）。
   */
  modes: string[];
  name: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PluginListParams".
 */
export interface PluginListParams {
  /**
   * 查询哪个工作目录的插件；`None` 表示用会话自己的 cwd。
   */
  session_id?: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PluginListResult".
 */
export interface PluginListResult {
  plugins: PluginInfo[];
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PluginReloadParams".
 */
export interface PluginReloadParams {
  /**
   * 重载哪个工作目录的插件；`None` 表示用会话自己的 cwd。
   */
  session_id?: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PluginReloadResult".
 */
export interface PluginReloadResult {
  /**
   * 重载后的完整插件清单（与 `plugin/list` 相同）。
   */
  plugins: PluginInfo[];
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PluginRunCommandParams".
 */
export interface PluginRunCommandParams {
  args?: string;
  /**
   * 命令名，不含前导斜杠。
   */
  name: string;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PluginRunCommandResult".
 */
export interface PluginRunCommandResult {
  /**
   * 插件返回的文本；前端按普通输出展示。
   */
  text: string;
}
/**
 * `session/prompt` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PromptParams".
 */
export interface PromptParams {
  /**
   * 本条输入是代理间消息：携带来源元信息，写入 `Entry::Message.agent`。
   */
  agent_message?: AgentMessageMeta | null;
  /**
   * 在同一主操作槽与提示锁内创建并激活会话持久目标，再以本条用户消息执行首轮；
   * 冲突、已有未完成目标或目标正文为空时零副作用（不写用户消息与 `GoalChange`）。
   * 与 `mode: Some(PromptMode::Ask)`、`enter_plan` 及活跃 `grill` 互斥。
   */
  enter_goal?: boolean;
  /**
   * 在同一主操作槽与提示锁内先原子进入持久 plan 模式，再执行本条提示；
   * 冲突或输入校验失败时零副作用（不改写 `plan_active`）。
   * 与 `mode: Some(PromptMode::Ask)` 互斥，同时传入时由 Core 拒绝。
   */
  enter_plan?: boolean;
  /**
   * 本条输入是一轮 goal 续跑：携带来源元信息，写入 `Entry::Message.goal`。
   * 只由 core 内部的续轮驱动设置，前端不直接传。
   */
  goal_round?: GoalRoundMeta | null;
  /**
   * 在 plan 模式下（或配合 `enter_plan = true`）原子设定本次启动的 Grill 访谈强度。
   */
  grill?: GrillIntensity | null;
  /**
   * 本条用户消息的输入；多模态按顺序排列。
   */
  input: InputPart[];
  /**
   * 单次提示的模型请求轮数上限：达到后停止继续请求，以
   * [`crate::FinishReason::MaxTurns`] 结束。`None` 表示无限制（默认）。
   * 仅约束该次 `session/prompt`，不持久化。
   */
  max_turns?: number | null;
  /**
   * 仅对该次提示生效的执行模式；`None` 使用会话当前模式（plan 模式照常生效）。
   *
   * 供 `/ask` 这类单条只读问答使用：core 据此收紧该次 `session/prompt`
   * 的工具权限，结束后不持久化，也不推送事件。
   */
  mode?: PromptMode | null;
  /**
   * 目标会话。
   */
  session_id: string;
}
/**
 * 一次提示的终态。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "PromptResult".
 */
export interface PromptResult {
  /**
   * 结束原因。
   */
  finish_reason:
    | "Stop"
    | "StopSequence"
    | "Length"
    | "ToolCalls"
    | "ContentFilter"
    | "Refusal"
    | "PauseTurn"
    | "Cancelled"
    | "Interrupted"
    | "LoopDetected"
    | "MaxTurns"
    | {
        Other: string;
      };
  message: Message2;
  /**
   * 提示 ID；由 core 生成，对协议层不透明。
   */
  prompt_id: string;
  /**
   * 会话 ID。
   */
  session_id: string;
  usage: Usage2;
}
/**
 * 一条对话消息。
 *
 * 角色与内容块合法组合（编码器在历史完整性校验中强制执行）：
 *
 * | 角色 | 允许的内容块 |
 * |---|---|
 * | `System` / `Developer` | `Text` |
 * | `User` | `Text`、`Image`、`Media` |
 * | `Assistant` | `Text`、`Reasoning`、`ToolCall` |
 * | `Tool` | 恰好一个 `ToolResult` |
 * | `Custom` | `Text` |
 */
export interface Message2 {
  /**
   * 内容块，顺序即线上顺序（Anthropic 下与线上块顺序一致）。
   */
  content: ContentPart[];
  /**
   * 消息角色。
   */
  role: "System" | "Developer" | "User" | "Assistant" | "Tool" | "Custom";
}
/**
 * token 用量。
 */
export interface Usage2 {
  /**
   * 写入提示缓存的输入 token 数（Anthropic 专有）。
   */
  cache_creation_input_tokens?: number | null;
  /**
   * 命中提示缓存的输入 token 数。
   */
  cached_input_tokens?: number | null;
  /**
   * 完整输入 token 数，含缓存命中与缓存写入部分。
   */
  input_tokens: number;
  /**
   * 输出 token 数。
   */
  output_tokens: number;
  /**
   * 思维链 token 数。
   */
  reasoning_tokens?: number | null;
  /**
   * 上游给出的总量；缺失时为 `None`。
   */
  total_tokens?: number | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "QueuePrompt".
 */
export interface QueuePrompt {
  input: InputPart[];
  mode?: PromptMode | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "QueueItem".
 */
export interface QueueItem {
  item_id: string;
  mode?: PromptMode | null;
  shell: boolean;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "QueueReceipt".
 */
export interface QueueReceipt {
  change: QueueChange;
  entry_id?: string | null;
  item_id: string;
  request_id: string;
  version: number;
}
/**
 * 可广播的轻量投影，不包含正文、附件或请求回执。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "QueueSnapshot".
 */
export interface QueueSnapshot {
  items: QueueItem[];
  paused?: QueuePause | null;
  submitting?: string | null;
  /**
   * 已领取提示的预留用户条目，允许前端只按 ID 识别提交事件。
   */
  submitting_entry_id?: string | null;
  version: number;
}
/**
 * 会话挂起或中断后尚未完成的可恢复工作摘要（供前端提示一键继续）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "RecoverableWorkSummary".
 */
export interface RecoverableWorkSummary {
  /**
   * 是否存在处于活跃态但暂停续跑的会话目标。
   */
  active_goal?: boolean;
  /**
   * 主会话当前回合是否处于挂起/未正常结束状态。
   */
  prompt_suspended?: boolean;
  /**
   * 主导挂起原因（用于向用户说明为何停在此处）。
   */
  reason?: SuspendReasonKind | null;
  /**
   * 可恢复挂起或崩溃中断的子代理数量。
   */
  suspended_agents?: number;
  /**
   * 运行中的蜂群是否因暂停或进程重启而解除调度与监控布防（无挂起工蜂时仍需提示恢复）。
   */
  swarm_paused?: boolean;
}
/**
 * 前滚候选列表的独立分页；正文保持完整，超预算的单条候选独占一页。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "RedoPageParams".
 */
export interface RedoPageParams {
  before_entry_id?: string | null;
  max_entries: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceCandidate".
 */
export interface ResourceCandidate {
  append_space: boolean;
  description: string;
  kind: string;
  label: string;
  /**
   * `label` 中被查询命中的字符下标（按 Unicode 标量计、升序），供前端高亮；无查询时为空。
   */
  matches?: number[];
  uri: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceCompleteParams".
 */
export interface ResourceCompleteParams {
  /**
   * 草稿工作目录；省略时使用 core 启动目录。
   */
  cwd?: string | null;
  /**
   * `@` 可按 `file` 或 `dir` 筛选；`//` 指定 `session` 时仅返回有内容的会话资源入口。
   */
  kind?: string | null;
  prefix: string;
  /**
   * 已建会话优先使用会话目录；省略时按 `cwd` 补全工作区路径与技能。
   */
  session_id?: string | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceCompleteResult".
 */
export interface ResourceCompleteResult {
  candidates: ResourceCandidate[];
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceInspectParams".
 */
export interface ResourceInspectParams {
  /**
   * 草稿工作目录；省略时使用 core 启动目录。无会话时只校验 `@路径` 与技能引用。
   */
  cwd?: string | null;
  /**
   * 原样的引用 token，如 `@src/main.rs`、`skill://review`。
   */
  refs: string[];
  session_id?: string | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceInspectResult".
 */
export interface ResourceInspectResult {
  /**
   * 与 `refs` 逐项对齐；无效引用为 `None`。
   */
  refs: (ResourceRefInfo | null)[];
}
/**
 * 一个有效引用的展示信息。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceRefInfo".
 */
export interface ResourceRefInfo {
  /**
   * 悬停详情：绝对路径或说明。
   */
  detail?: string | null;
  /**
   * `file` / `dir` / `skill` / `local` / `history` / `artifact` / `tool`。
   */
  kind: string;
  /**
   * 控件上显示的短名（文件名、skill 名等）。
   */
  label: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceListBatchItem".
 */
export interface ResourceListBatchItem {
  error?: string | null;
  result?: ResourceListResult | null;
  /**
   * 回显请求的 URI。
   */
  uri: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceListResult".
 */
export interface ResourceListResult {
  entries: ResourceListEntry[];
  truncated: boolean;
  /**
   * 回显请求的 URI。
   */
  uri: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceListEntry".
 */
export interface ResourceListEntry {
  /**
   * 补充说明（如 skill 的 description）。
   */
  description?: string | null;
  kind: FsEntryKind;
  /**
   * 修改时间（epoch 毫秒）。
   */
  modified_ms?: number | null;
  /**
   * 展示名（文件名或命名空间名）。
   */
  name: string;
  /**
   * 字节数；仅文件有值。
   */
  size?: number | null;
  /**
   * 从内容头部提取的自然语言标题（计划、交互组件与用户交付工件）；无法提取时省略。
   */
  title?: string | null;
  /**
   * 子项 URI：`kind == "dir"` 可继续 `resource/list`，`"file"` 可 `resource/read`。
   */
  uri: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceListBatchParams".
 */
export interface ResourceListBatchParams {
  session_id: string;
  /**
   * 要列举的 URI 列表，上限 [`crate::methods::fs::FS_BATCH_MAX_ITEMS`]。
   */
  uris: string[];
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceListBatchResult".
 */
export interface ResourceListBatchResult {
  /**
   * 与请求 `uris` 顺序逐项对齐。
   */
  items: ResourceListBatchItem[];
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceListParams".
 */
export interface ResourceListParams {
  session_id: string;
  /**
   * 要列举的 URI；`""` 是根（列出各命名空间入口）。
   */
  uri: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceReadParams".
 */
export interface ResourceReadParams {
  /**
   * 最多读取的字节数；缺省与上限同 `fs/read_file`。
   */
  max_bytes?: number | null;
  session_id: string;
  uri: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceReadResult".
 */
export interface ResourceReadResult {
  /**
   * UTF-8 正文；`encoding == "binary"` 时为 `None`。
   */
  content?: string | null;
  /**
   * 内容编码判定。
   */
  encoding: "utf8" | "binary";
  /**
   * 修改时间（epoch 毫秒）；取不到时为 `None`。
   */
  modified_ms?: number | null;
  /**
   * 资源实际字节数（不受 `max_bytes` 截断影响）。
   */
  size: number;
  /**
   * 资源超过 `max_bytes`，只回了头部（在字符边界截断）。
   */
  truncated: boolean;
  /**
   * 回显请求的 URI。
   */
  uri: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceWriteParams".
 */
export interface ResourceWriteParams {
  content: string;
  /**
   * 为 `true` 时原子新建文件，目标已存在时报错而不覆盖旧版本。
   */
  create_only?: boolean;
  session_id: string;
  uri: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ResourceWriteResult".
 */
export interface ResourceWriteResult {
  /**
   * 写入后的修改时间（epoch 毫秒）；取不到时为 `None`。
   */
  modified_ms?: number | null;
  /**
   * 写入后的实际字节数。
   */
  size: number;
  /**
   * 回显规范化后的目标 URI。
   */
  uri: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SandboxModeOption".
 */
export interface SandboxModeOption {
  available: boolean;
  mode: SessionPermission;
  protections: string[];
  reason?: string | null;
}
/**
 * 服务端能力。
 *
 * `session_locking = false` 的 core：`SessionInfo.lock` 恒为 `None`，
 * `session/unlock` 返回 [`crate::RpcErrorCode::NotSupported`]。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ServerCapabilities".
 */
export interface ServerCapabilities1 {
  /**
   * 是否会向前端发起 [`crate::methods::ask::AskParams`]。
   */
  ask_requests?: boolean;
  /**
   * 是否会发起 [`crate::methods::permission::PermissionRequestParams`] 反向请求。
   */
  permission_requests?: boolean;
  /**
   * 是否实现跨进程会话锁语义。
   */
  session_locking?: boolean;
  /**
   * 支持按前置任务派发的持久队列。
   */
  session_queue?: boolean;
}
/**
 * 服务端自报家门。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ServerInfo".
 */
export interface ServerInfo1 {
  /**
   * 程序名，如 `moc-core`。
   */
  name: string;
  /**
   * 版本。
   */
  version: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionAttachParams".
 */
export interface SessionAttachParams {
  /**
   * Web 对话历史的按需工具投影；不改变订阅或快照游标。
   */
  chat_preview?: boolean;
  /**
   * 请求 `Control` 但无法取得写租约时，自动降级为只读 `Observe` 订阅而非报错。
   */
  fallback_observe?: boolean;
  full_messages?: boolean;
  /**
   * 是否包含同一时点的历史页；`false` 仅获取运行态投影并建立订阅。
   */
  include_history?: boolean;
  /**
   * 是否一并采集上下文占用、插件清单与 MCP 状态，减少首次附着时的串行往返。
   */
  include_side_data?: boolean;
  max_entries?: number | null;
  max_message_bytes?: number | null;
  /**
   * `session/attach` 的访问模式。
   */
  mode?: "control" | "observe";
  plan_page?: PlanPageParams | null;
  redo_page?: RedoPageParams | null;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionAttachResult".
 */
export interface SessionAttachResult {
  epoch: number;
  read_only: boolean;
  seq: number;
  snapshot: SessionAttachSnapshotPayload;
  subscription_id: string;
}
/**
 * 同一一致性边界冻结的完整会话快照。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSnapshot".
 */
export interface SessionSnapshot {
  active_operation?: LiveOperationSnapshot | null;
  agents?: AgentInfo[];
  boost?: BoostSummary | null;
  btw_turns?: BtwTurnSnapshot[];
  /**
   * 附带采集的上下文占用摘要（仅在 `include_side_data` 为真且采集成功时返回）。
   */
  context_usage?: ContextUsageResult | null;
  /**
   * 当前会话是否存在尚未收回或未接管的 Fusion 搭档交接。
   */
  fusion_pending?: boolean;
  /**
   * 当前 Plan 周期内累计的访谈决策短签（`include_history = false` 时亦可独立同步）。
   */
  grill_decisions?: GrillDecision[];
  history?: SessionLoadPageResult | null;
  job_outputs?: {
    [k: string]: string;
  };
  jobs?: JobInfo[];
  last_outcome?: OperationOutcomeSummary | null;
  /**
   * 与流式输出分离。生成结束后，收尾和交接期间仍有主操作。
   */
  main_operation_id?: string | null;
  /**
   * 附带采集的 MCP 运行态快照（仅在 `include_side_data` 为真且采集成功时返回）。
   */
  mcp_status?: McpStatusSnapshot | null;
  pending_interactions?: PendingInteraction[];
  plan_reviews?: PlanReviewSummary[];
  /**
   * 附带采集的项目插件列表（仅在 `include_side_data` 为真且采集成功时返回）。
   */
  plugins?: PluginInfo[] | null;
  queue?: QueueSnapshot | null;
  read_only: boolean;
  /**
   * 挂起/中断后的可恢复工作摘要；无可恢复项或当前仍在运行时为 `None`。
   */
  recoverable?: RecoverableWorkSummary | null;
  session: SessionInfo;
  skills_compact?: SkillsCompactSnapshot | null;
  swarm?: SwarmSummary | null;
  turbo?: TurboSummary | null;
}
/**
 * `session/load_page` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionLoadPageResult".
 */
export interface SessionLoadPageResult {
  chat?: ChatHistoryPreview | null;
  child_calls?: TranscriptChildCall1[];
  content_truncated?: boolean;
  entries: TranscriptEntry[];
  /**
   * 当前会话目标；无目标或旧 core 为 `None`。
   */
  goal?: GoalView | null;
  /**
   * 当前 Plan 周期内累计的访谈决策短签。
   */
  grill_decisions?: GrillDecision[];
  has_more: boolean;
  /**
   * 对话首屏从半轮开始时单独投影的用户消息；续读仍以 entries 的首条记录为游标。
   */
  partial_user?: TranscriptEntry | null;
  plans?: PlanInfo[];
  /**
   * 还有更早计划时，下一次请求使用的排他上界。
   */
  plans_before?: number | null;
  /**
   * 最近一次回退截掉、仍可前滚接回的 transcript 条目；栈顶以外的更早回退不提供。
   */
  redo_entries?: TranscriptEntry[];
  redo_has_more?: boolean;
  redo_tip_entry_id?: string | null;
  session: SessionInfo;
  todos?: TodoPhase[];
  /**
   * 整个会话已提交的用户图片数，不随历史分页或图片预览省略而变化。
   */
  user_image_count?: number;
}
/**
 * 一条会话的元信息。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionInfo".
 */
export interface SessionInfo {
  /**
   * spawn 时选定的 agent preset 名；普通子代理与普通会话为 `None`。
   */
  agent_preset?: string | null;
  /**
   * 当前自主程度。
   */
  autonomy?: "default" | "dont_ask" | "unattended";
  /**
   * 创建时间的 UNIX 毫秒时间戳。
   */
  created_at_ms: number;
  /**
   * 工作目录。
   */
  cwd: string;
  /**
   * 有效委托深度：顶层会话为 0，直接子代理为 1。旧 header 未记录深度的
   * 子代理按 1 处理。
   */
  delegation_depth?: number;
  /**
   * 当前会话引擎。
   */
  engine?: "standard" | "ptc" | "clm_experimental";
  /**
   * 引擎是否已锁定：会话跑过第一条用户提示后为真，此后 `session/set_engine` 会被拒绝。
   */
  engine_locked?: boolean;
  /**
   * Fast Mode 开关；当前模型支持时请求带 `service_tier = "fast"`。
   */
  fast_mode?: boolean;
  /**
   * 消息回退分叉的来源会话 ID。**纯用户侧出身信息**：分叉在模型侧与普通会话
   * 完全一致，模型永远不会看到它。
   */
  forked_from?: string | null;
  /**
   * Plan 模式下的 Grill 访谈强度。
   *
   * 仅在 `plan_active == true` 时允许非 `Off`；退出或批准 Plan 时自动归零。
   * 切换回 `Off` 回归普通 Plan 默认要求（阻塞性歧义或重大影响决策仍应先用 `ask` 确认）。
   */
  grill?: "off" | "quick" | "balanced" | "deep";
  /**
   * 会话 ID，由 core 生成（如 `ses_7f3a`）。
   */
  id: string;
  /**
   * 锁投影；`None` 表示当前没有其它进程在该会话里跑提示。
   */
  lock?: SessionLockInfo | null;
  /**
   * 当前模型 ID。
   */
  model: string;
  /**
   * 父会话 ID：只有 `spawn_agent` 出来的子代理会话有，其余会话为 `None`。
   */
  parent_session_id?: string | null;
  /**
   * 待用户审阅的计划数（状态为 `PlanStatus::Submitted` 的计划）。
   */
  pending_plans?: number;
  /**
   * 会话命令执行权限。
   */
  permission?: ("full" | "workspace") | "yolo" | "workspace_only";
  /**
   * plan 模式是否激活；激活时本次各次提示按计划模式运行。
   */
  plan_active?: boolean;
  /**
   * 标题。
   */
  title: string;
  /**
   * 最近一次更新的 UNIX 毫秒时间戳。
   */
  updated_at_ms: number;
  /**
   * 受管工作树元信息；普通目录会话为 `None`。
   */
  worktree?: SessionWorktreeMeta | null;
}
/**
 * 会话锁的投影。
 *
 * 只用于**展示**：锁的判定与持有在 core，协议层不参与互斥。前端看到
 * `Some(_)` 时应当把该会话渲染为只读，并提示持有者（进程名与 pid）。
 *
 * 内核文件锁没有安全的跨进程抢占方式，core 不会因为 `unlock` 而清除别人的锁：
 * 要接管会话，请让持有者 `session/unload` 或退出进程。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionLockInfo".
 */
export interface SessionLockInfo {
  /**
   * 上锁时间的 UNIX 毫秒时间戳。
   */
  acquired_at_ms: number;
  /**
   * 持锁前端形态（`tui` / `webui` / `desktop`）。
   */
  frontend: string;
  /**
   * 持锁进程 PID。
   */
  pid: number;
  /**
   * 进程名；`None` 表示 core 未取到。
   */
  process_name?: string | null;
}
/**
 * 挂在 [`SessionInfo`] 上的受管工作树元信息。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionWorktreeMeta".
 */
export interface SessionWorktreeMeta {
  /**
   * 创建时选定的基线分支或远程引用（如 `main`、`origin/main`）。
   */
  base_branch: string;
  /**
   * 当前关联的本地分支名（如 `moc/7f3a9c` 或自定义名）。
   */
  branch: string;
  /**
   * 受管工作树标识（如 `wt_7f3a9c`）。
   */
  id: string;
  /**
   * 是否由 moc 创建并托管（仅 `true` 参与自动回收与删会话联动）。
   */
  managed?: boolean;
  /**
   * 受管工作树目录路径。
   */
  path: string;
  /**
   * 最近一次准备失败的摘要（仅 `PrepareFailed` 时存在）。
   */
  prepare_error?: string | null;
  /**
   * 主仓库工作树根路径（用于侧栏归组、配置继承与回退主目录）。
   */
  repo_root: string;
  /**
   * 当前生命周期状态。
   */
  status?: "active" | "preparing" | "prepare_failed" | "cleaned" | "detached_main";
}
/**
 * 全局 `skills/compact` 投影快照与进度载荷。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SkillsCompactSnapshot".
 */
export interface SkillsCompactSnapshot {
  action: SkillsCompactAction;
  completed?: number;
  error?: string | null;
  operation_id: string;
  phase: SkillsCompactStatePhase;
  result?: SkillsCompactResult | null;
  session_id?: string | null;
  skipped?: number;
  total?: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SkillsCompactResult".
 */
export interface SkillsCompactResult {
  compressed: number;
  /**
   * 只用于临时命令结果，不追加到 transcript。
   */
  message: string;
  removed: number;
  skipped: number;
  tokens_after: number;
  tokens_before: number;
  warnings: string[];
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmSummary".
 */
export interface SwarmSummary {
  automatic: boolean;
  head: number;
  paused: boolean;
  phase: SwarmPhase;
  pulse?: SwarmPulse;
  revision: number;
  root_id: string;
  swarm_id: string;
  title: string;
  version: number;
}
/**
 * 随会话通知一起下发；关闭看板时不需要再拉名册。人数包含协调者和辅助成员。
 */
export interface SwarmPulse {
  interrupted: number;
  members: number;
  queued: number;
  /**
   * 未移除的非辅助工蜂数量；历史日志未记录该字段时为 `None`，冷投影按 `members > 1` 回退。
   */
  workers?: number | null;
  working: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TurboSummary".
 */
export interface TurboSummary {
  candidates: TurboCandidate[];
  elapsed_ms: number;
  message: string;
  phase: TurboPhase;
  revision: number;
  selection: TurboSelection;
  started_ms: number;
  task_id: string;
  tokens: number;
  verification_ms: number;
  version: number;
  wait_ms: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TurboCandidate".
 */
export interface TurboCandidate {
  attempt: number;
  direction: string;
  files: number;
  group: string;
  id: string;
  model: string;
  reason: string;
  status: TurboStatus;
  tests: number;
}
/**
 * `session/cancel` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionCancelParams".
 */
export interface SessionCancelParams {
  /**
   * 定向取消的目标操作 ID；省略时取消该会话当前主操作。
   */
  operation_id?: string | null;
  /**
   * 目标会话。
   */
  session_id: string;
}
/**
 * `session/cancel` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionCancelResult".
 */
export interface SessionCancelResult {
  /**
   * 是否真的取消了进行中的提示。
   */
  cancelled: boolean;
}
/**
 * `session/compact` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionCompactParams".
 */
export interface SessionCompactParams {
  /**
   * 可选：仅用于本次压缩的模型选择器（`<provider>/<model>[:<level>]`，支持省略或携带 `model://` 前缀）；
   * 缺省使用会话当前模型。压缩完成后会话继续使用原模型。
   */
  model?: string | null;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionContextCloseParams".
 */
export interface SessionContextCloseParams {
  session_id: string;
  view_id: string;
}
/**
 * 打开当前上下文；指定 view_id 时只读取已冻结视图的后续目录页。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionContextContentParams".
 */
export interface SessionContextContentParams {
  cursor?: number | null;
  limit?: number | null;
  session_id: string;
  view_id?: string | null;
}
/**
 * `session/context` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionContextParams".
 */
export interface SessionContextParams {
  /**
   * 目标会话。
   */
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionContextReadParams".
 */
export interface SessionContextReadParams {
  cursor?: number | null;
  limit?: number | null;
  node_id: string;
  session_id: string;
  view_id: string;
}
/**
 * `session/continuation_hold` 参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionContinuationHoldParams".
 */
export interface SessionContinuationHoldParams {
  /**
   * `true` 表示当前连接有本地排队项需要优先执行；`false` 表示已清空并交回自动续跑权。
   */
  held: boolean;
  /**
   * 目标会话。
   */
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionDebugInfoParams".
 */
export interface SessionDebugInfoParams {
  session_id: string;
}
/**
 * `/debuginfo` 响应：包含面向终端的本地化纯文本与面向富前端的结构化统计。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionDebugInfoResult".
 */
export interface SessionDebugInfoResult {
  /**
   * 按发生顺序排列的压缩记录；旧响应没有此字段。
   */
  compaction_history?: CompactionInfo[];
  /**
   * 上下文压缩次数。
   */
  compactions: number;
  /**
   * 本地化纯文本报告（供 TUI/CLI 输出与纯文本复制）。
   */
  text: string;
  /**
   * 按调用次数降序、名称升序排列的工具统计行。
   */
  tools: ToolUsageRow[];
  total: ToolUsageCounts1;
}
/**
 * 单个工具的调用统计行。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolUsageRow".
 */
export interface ToolUsageRow {
  counts: ToolUsageCounts;
  name: string;
}
/**
 * 单个工具或总计的执行结果计数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolUsageCounts".
 */
export interface ToolUsageCounts {
  calls: number;
  cancelled: number;
  completed: number;
  denied: number;
  error: number;
  pending: number;
}
/**
 * 单个工具或总计的执行结果计数。
 */
export interface ToolUsageCounts1 {
  calls: number;
  cancelled: number;
  completed: number;
  denied: number;
  error: number;
  pending: number;
}
/**
 * `session/delete` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionDeleteParams".
 */
export interface SessionDeleteParams {
  /**
   * 目标会话。
   */
  session_id: string;
  /**
   * 目标会话关联受管工作树时的处置策略；缺省为 `Default`。
   */
  worktree_action?:
    | "default"
    | "keep"
    | "transfer_swarm"
    | "force_remove"
    | "force_remove_with_branch";
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionDetachParams".
 */
export interface SessionDetachParams {
  session_id: string;
  subscription_id: string;
}
/**
 * `session/dismiss_degradation` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionDismissDegradationParams".
 */
export interface SessionDismissDegradationParams {
  session_id: string;
  wave_id: string;
}
/**
 * `session/dismiss_degradation` 的返回结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionDismissDegradationResult".
 */
export interface SessionDismissDegradationResult {
  /**
   * 本次是否实际写入了新的静音记录（已静音时幂等返回 `false`）。
   */
  dismissed: boolean;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionEnvironmentParams".
 */
export interface SessionEnvironmentParams {
  bind_generation?: number | null;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionEnvironmentResult".
 */
export interface SessionEnvironmentResult {
  bound_at_ms?: number | null;
  generation: number;
  source?: string | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionExportParams".
 */
export interface SessionExportParams {
  /**
   * 绝对路径或相对于会话工作区的路径；省略时自动命名，已有文件不覆盖。
   */
  path?: string | null;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionExportResult".
 */
export interface SessionExportResult {
  /**
   * 正文的 JSON 编码超过 8 MiB 时省略，文件仍完整保存。
   */
  content?: string | null;
  path: string;
}
/**
 * `session/fork` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionForkParams".
 */
export interface SessionForkParams {
  /**
   * 可选分叉消息 ID；省略时分叉整段历史。
   * 指向普通用户消息时不包含该消息本身（通过 `restored_user` 返回给前端编辑重发）；
   * 指向助手消息时包含该消息及紧随其后的匹配工具结果。
   */
  entry_id?: string | null;
  /**
   * 源会话 ID（必须是顶层会话，不能是子代理）。
   */
  session_id: string;
  /**
   * 可选自定义标题；省略或空白时在源会话标题后附加 `(fork)` 后缀。
   */
  title?: string | null;
}
/**
 * `session/fork` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionForkResult".
 */
export interface SessionForkResult {
  /**
   * 当 `entry_id` 指向普通用户消息时返回该条完整消息（已重写上传附件路径），
   * 供前端直接回填到新会话输入框（Fork & edit）。
   */
  restored_user?: TranscriptEntry | null;
  session: SessionInfo1;
}
/**
 * 一条会话的元信息。
 */
export interface SessionInfo1 {
  /**
   * spawn 时选定的 agent preset 名；普通子代理与普通会话为 `None`。
   */
  agent_preset?: string | null;
  /**
   * 当前自主程度。
   */
  autonomy?: "default" | "dont_ask" | "unattended";
  /**
   * 创建时间的 UNIX 毫秒时间戳。
   */
  created_at_ms: number;
  /**
   * 工作目录。
   */
  cwd: string;
  /**
   * 有效委托深度：顶层会话为 0，直接子代理为 1。旧 header 未记录深度的
   * 子代理按 1 处理。
   */
  delegation_depth?: number;
  /**
   * 当前会话引擎。
   */
  engine?: "standard" | "ptc" | "clm_experimental";
  /**
   * 引擎是否已锁定：会话跑过第一条用户提示后为真，此后 `session/set_engine` 会被拒绝。
   */
  engine_locked?: boolean;
  /**
   * Fast Mode 开关；当前模型支持时请求带 `service_tier = "fast"`。
   */
  fast_mode?: boolean;
  /**
   * 消息回退分叉的来源会话 ID。**纯用户侧出身信息**：分叉在模型侧与普通会话
   * 完全一致，模型永远不会看到它。
   */
  forked_from?: string | null;
  /**
   * Plan 模式下的 Grill 访谈强度。
   *
   * 仅在 `plan_active == true` 时允许非 `Off`；退出或批准 Plan 时自动归零。
   * 切换回 `Off` 回归普通 Plan 默认要求（阻塞性歧义或重大影响决策仍应先用 `ask` 确认）。
   */
  grill?: "off" | "quick" | "balanced" | "deep";
  /**
   * 会话 ID，由 core 生成（如 `ses_7f3a`）。
   */
  id: string;
  /**
   * 锁投影；`None` 表示当前没有其它进程在该会话里跑提示。
   */
  lock?: SessionLockInfo | null;
  /**
   * 当前模型 ID。
   */
  model: string;
  /**
   * 父会话 ID：只有 `spawn_agent` 出来的子代理会话有，其余会话为 `None`。
   */
  parent_session_id?: string | null;
  /**
   * 待用户审阅的计划数（状态为 `PlanStatus::Submitted` 的计划）。
   */
  pending_plans?: number;
  /**
   * 会话命令执行权限。
   */
  permission?: ("full" | "workspace") | "yolo" | "workspace_only";
  /**
   * plan 模式是否激活；激活时本次各次提示按计划模式运行。
   */
  plan_active?: boolean;
  /**
   * 标题。
   */
  title: string;
  /**
   * 最近一次更新的 UNIX 毫秒时间戳。
   */
  updated_at_ms: number;
  /**
   * 受管工作树元信息；普通目录会话为 `None`。
   */
  worktree?: SessionWorktreeMeta | null;
}
/**
 * `session/goal` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionGoalParams".
 */
export interface SessionGoalParams {
  action: GoalAction;
  /**
   * 目标会话。
   */
  session_id: string;
}
/**
 * `session/goal` 的结果：变更后的当前目标（clear 或无目标时为 `None`）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionGoalResult".
 */
export interface SessionGoalResult {
  goal?: GoalView | null;
}
/**
 * `session/load_page` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionLoadPageParams".
 */
export interface SessionLoadPageParams {
  /**
   * 只返回该条目之前的历史；省略时返回最新一页。
   */
  before_entry_id?: string | null;
  /**
   * Web 对话页只预取正文和工具预览，完整工具载荷另行读取。
   */
  chat_preview?: boolean;
  /**
   * 保留完整正文、图片和关联子工具结果，忽略单条投影预算；页预算按父调用组计量。
   * 单个超大条目独占一页；需要跨帧读取时使用 `session/history`。
   */
  full_messages?: boolean;
  /**
   * 返回条目数；core 会限制到安全范围。
   */
  max_entries: number;
  /**
   * 单条消息展示投影的字节预算；不影响 transcript 原文。
   */
  max_message_bytes?: number | null;
  plan_page?: PlanPageParams | null;
  /**
   * 显式指定时前滚候选受分页预算限制；省略保持旧返回形状。
   */
  redo_page?: RedoPageParams | null;
  session_id: string;
}
/**
 * 会话附属目录分组。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionInspectGroup".
 */
export interface SessionInspectGroup {
  /**
   * 原始目录名（如 `plans`、`artifacts`、`outputs`、`jobs`）。
   */
  key: string;
  /**
   * 本地化展示标签（如 `Plans · local://`）。
   */
  label: string;
  /**
   * 磁盘绝对路径。
   */
  path: string;
  /**
   * 对应的会话资源命名空间 URI（存在时前端可直接定位到会话文件树）。
   */
  resource_uri?: string | null;
  space: SessionSpaceStats;
}
/**
 * 某一类存储空间的统计。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSpaceStats".
 */
export interface SessionSpaceStats {
  bytes: number;
  files: number;
  incomplete?: boolean;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionInspectParams".
 */
export interface SessionInspectParams {
  session_id: string;
}
/**
 * `/session` 响应：包含面向终端的本地化纯文本与面向富前端的结构化元数据。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionInspectResult".
 */
export interface SessionInspectResult {
  cache: SessionSpaceStats;
  children: SessionSpaceStats;
  compressed: boolean;
  created_at_ms: number;
  cwd: string;
  forked_from?: string | null;
  groups: SessionInspectGroup[];
  id: string;
  own: SessionSpaceStats;
  parent_session_id?: string | null;
  sidecar_dir: string;
  /**
   * 本地化纯文本报告（供 TUI/CLI 输出与纯文本复制）。
   */
  text: string;
  title: string;
  transcript_bytes: number;
  transcript_path: string;
  transcript_state: SessionLogState;
  updated_at_ms: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionInteractionReplyParams".
 */
export interface SessionInteractionReplyParams {
  interaction_id: string;
  operation_id?: string | null;
  resolution: InteractionResolution;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionInteractionReplyResult".
 */
export interface SessionInteractionReplyResult {
  /**
   * 交互已由其他连接或取消路径先行结算。
   */
  already_settled?: boolean;
  /**
   * 本次回复是否成为该交互的唯一有效结算。
   */
  settled: boolean;
}
/**
 * `session/list` 的参数：空对象。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionListParams".
 */
export interface SessionListParams {}
/**
 * `session/list` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionListResult".
 */
export interface SessionListResult {
  /**
   * 会话列表；core 按 `updated_at_ms` 降序排列。
   */
  sessions: SessionInfo[];
  /**
   * 带版本号的运行状态摘要，与 `session/status_updated` 按版本合并。
   */
  statuses?: SessionStatusSummary[];
}
/**
 * 单个会话带单调版本号的简要运行状态。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionStatusSummary".
 */
export interface SessionStatusSummary {
  active_operation_id?: string | null;
  active_operation_kind?: OperationKind | null;
  /**
   * 当前主操作的开始时间，运行中的进度更新不改变此值。
   */
  active_operation_started_at_ms?: number | null;
  /**
   * 运行态下的细分子阶段（重试中 / 压缩中 / 常规工作）。
   */
  activity_kind?: SessionActivityKind | null;
  /**
   * 浏览器当前是否处于等待人工介入态（登录、验证码、2FA 等）。
   */
  browser_waiting?: boolean;
  /**
   * 最近一次已完成主操作或持久化回放的精简终态（失败/护栏停止/取消）。
   */
  last_outcome?: SessionOutcomeStatus | null;
  pending_interactions?: number;
  pending_plans?: number;
  /**
   * 自动重试时的当前尝试序号（1 起）。
   */
  retry_attempt?: number | null;
  /**
   * 自动重试时的最大尝试次数。
   */
  retry_max_attempts?: number | null;
  session_id: string;
  state: SessionRunState;
  /**
   * 根会话关联蜂群的精简运行态（不覆盖协调者自身的 `state`）。
   */
  swarm?: SessionSwarmStatus | null;
  title?: string | null;
  updated_at_ms?: number | null;
  /**
   * 按 `session_id` 单调递增的状态版本，防止晚返回的 `session/list` 覆盖较新通知。
   */
  version: number;
  /**
   * 当前最高优先级的待人工处理类别（含待审计划与浏览器人工暂停）。
   */
  waiting_kind?: SessionWaitingKind | null;
}
/**
 * 最近一次主操作或冷扫描持久化的精简终态摘要（供侧栏感知失败、护栏停止与取消）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionOutcomeStatus".
 */
export interface SessionOutcomeStatus {
  error?: string | null;
  finish_reason?: FinishReason | null;
  finished_at_ms?: number | null;
  operation_id?: string | null;
  phase: OperationPhase;
}
/**
 * 供侧栏展示的精简蜂群状态（仅含阶段、暂停标记与人数脉冲，不含名册与消息）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSwarmStatus".
 */
export interface SessionSwarmStatus {
  paused?: boolean;
  phase: SwarmPhase;
  pulse?: SwarmPulse1;
}
/**
 * 随会话通知一起下发；关闭看板时不需要再拉名册。人数包含协调者和辅助成员。
 */
export interface SwarmPulse1 {
  interrupted: number;
  members: number;
  queued: number;
  /**
   * 未移除的非辅助工蜂数量；历史日志未记录该字段时为 `None`，冷投影按 `members > 1` 回退。
   */
  workers?: number | null;
  working: number;
}
/**
 * `session/load` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionLoadParams".
 */
export interface SessionLoadParams {
  /**
   * 最多返回多少条 transcript 条目（从最新往前数）；`None` 表示全部。
   * `Some(0)` 只取会话元信息、todo 和计划，不带消息及子工具结果。
   */
  max_entries?: number | null;
  /**
   * 省略 todo、计划、子工具和目标正文；界面随后通过 `session/history` 获取完整状态。
   */
  omit_auxiliary?: boolean;
  /**
   * 只读打开：不取跨进程写租约，写操作会被 core 拒绝。
   *
   * 另一个 core 进程持有写租约时，只有只读打开能成功。
   */
  read_only?: boolean;
  /**
   * 目标会话。
   */
  session_id: string;
}
/**
 * `session/load` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionLoadResult".
 */
export interface SessionLoadResult {
  /**
   * PTC 子工具调用；不进入模型 transcript。
   */
  child_calls?: TranscriptChildCall1[];
  /**
   * transcript 条目；`truncated` 为真时只含最新的 `max_entries` 条。
   */
  entries: TranscriptEntry[];
  /**
   * 当前会话目标；无目标或旧 core 为 `None`。
   */
  goal?: GoalView | null;
  /**
   * 当前 Plan 周期内累计的访谈决策短签。
   */
  grill_decisions?: GrillDecision[];
  /**
   * 当前会话计划；空值兼容旧 core。
   */
  plans?: PlanInfo[];
  session: SessionInfo2;
  /**
   * 当前 todo 阶段；空值兼容旧 core。
   */
  todos?: TodoPhase[];
  /**
   * 是否因 `max_entries` 截断。
   */
  truncated: boolean;
  /**
   * 整个会话已提交的用户图片数，不受 `max_entries` 影响。
   */
  user_image_count?: number;
}
/**
 * 一条会话的元信息。
 */
export interface SessionInfo2 {
  /**
   * spawn 时选定的 agent preset 名；普通子代理与普通会话为 `None`。
   */
  agent_preset?: string | null;
  /**
   * 当前自主程度。
   */
  autonomy?: "default" | "dont_ask" | "unattended";
  /**
   * 创建时间的 UNIX 毫秒时间戳。
   */
  created_at_ms: number;
  /**
   * 工作目录。
   */
  cwd: string;
  /**
   * 有效委托深度：顶层会话为 0，直接子代理为 1。旧 header 未记录深度的
   * 子代理按 1 处理。
   */
  delegation_depth?: number;
  /**
   * 当前会话引擎。
   */
  engine?: "standard" | "ptc" | "clm_experimental";
  /**
   * 引擎是否已锁定：会话跑过第一条用户提示后为真，此后 `session/set_engine` 会被拒绝。
   */
  engine_locked?: boolean;
  /**
   * Fast Mode 开关；当前模型支持时请求带 `service_tier = "fast"`。
   */
  fast_mode?: boolean;
  /**
   * 消息回退分叉的来源会话 ID。**纯用户侧出身信息**：分叉在模型侧与普通会话
   * 完全一致，模型永远不会看到它。
   */
  forked_from?: string | null;
  /**
   * Plan 模式下的 Grill 访谈强度。
   *
   * 仅在 `plan_active == true` 时允许非 `Off`；退出或批准 Plan 时自动归零。
   * 切换回 `Off` 回归普通 Plan 默认要求（阻塞性歧义或重大影响决策仍应先用 `ask` 确认）。
   */
  grill?: "off" | "quick" | "balanced" | "deep";
  /**
   * 会话 ID，由 core 生成（如 `ses_7f3a`）。
   */
  id: string;
  /**
   * 锁投影；`None` 表示当前没有其它进程在该会话里跑提示。
   */
  lock?: SessionLockInfo | null;
  /**
   * 当前模型 ID。
   */
  model: string;
  /**
   * 父会话 ID：只有 `spawn_agent` 出来的子代理会话有，其余会话为 `None`。
   */
  parent_session_id?: string | null;
  /**
   * 待用户审阅的计划数（状态为 `PlanStatus::Submitted` 的计划）。
   */
  pending_plans?: number;
  /**
   * 会话命令执行权限。
   */
  permission?: ("full" | "workspace") | "yolo" | "workspace_only";
  /**
   * plan 模式是否激活；激活时本次各次提示按计划模式运行。
   */
  plan_active?: boolean;
  /**
   * 标题。
   */
  title: string;
  /**
   * 最近一次更新的 UNIX 毫秒时间戳。
   */
  updated_at_ms: number;
  /**
   * 受管工作树元信息；普通目录会话为 `None`。
   */
  worktree?: SessionWorktreeMeta | null;
}
/**
 * `session/new` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionNewParams".
 */
export interface SessionNewParams {
  /**
   * 工作目录；`None` 由 core 取自己的当前目录。
   */
  cwd?: string | null;
  /**
   * 新会话初始引擎；创建后即为会话引擎，跑过首条提示后锁定。
   */
  engine?: "standard" | "ptc" | "clm_experimental";
  /**
   * 新会话初始 Fast Mode 开关（通常继承上一会话）。
   */
  fast_mode?: boolean;
  /**
   * Plan 模式下的 Grill 访谈强度。
   *
   * 仅在 `plan_active == true` 时允许非 `Off`；退出或批准 Plan 时自动归零。
   * 切换回 `Off` 回归普通 Plan 默认要求（阻塞性歧义或重大影响决策仍应先用 `ask` 确认）。
   */
  grill?: "off" | "quick" | "balanced" | "deep";
  /**
   * 模型 ID；`None` 用 core 的默认模型。
   */
  model?: string | null;
  /**
   * 初始命令执行权限；未指定时按项目默认值。
   */
  permission?: SessionPermission | null;
  /**
   * 新会话直接进入 plan 模式。
   */
  plan_active?: boolean;
  /**
   * 来自同一目录的权限查询；Web 创建和切换时必填。
   */
  policy_version?: string | null;
  /**
   * 标题；`None` 由 core 生成（如取首条用户输入）。
   */
  title?: string | null;
  /**
   * 在新的受管 Git Worktree 中创建会话；`None` 表示直接使用 `cwd`。
   */
  worktree?: SessionNewWorktreeSpec | null;
}
/**
 * `session/new` 时请求创建新受管工作树的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionNewWorktreeSpec".
 */
export interface SessionNewWorktreeSpec {
  /**
   * 基线分支名（如 `main` 或 `origin/main`）；为空时取主仓库当前分支/HEAD。
   */
  base_branch?: string | null;
  /**
   * 可选新分支名；为空时按 `[worktree].branch_prefix` 自动生成。
   */
  branch?: string | null;
  /**
   * 当基线为主仓库当前分支且工作区脏时，复制未提交改动到新工作树（不清空主目录）。
   */
  carry_dirty?: boolean;
  /**
   * `base_branch` 是否为远程跟踪分支。
   */
  remote?: boolean;
}
/**
 * `session/pause` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPauseParams".
 */
export interface SessionPauseParams {
  /**
   * 目标会话 ID。
   */
  session_id: string;
}
/**
 * `session/pause` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPauseResult".
 */
export interface SessionPauseResult {
  /**
   * 被休眠挂起的子代理数量。
   */
  paused_agents: number;
  /**
   * 主会话是否有进行中的提示被休眠挂起。
   */
  paused_prompt: boolean;
  /**
   * 休眠前被终止的后台命令任务数量。
   */
  terminated_jobs: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPermissionOptionsParams".
 */
export interface SessionPermissionOptionsParams {
  cwd?: string | null;
  session_id?: string | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPermissionOptionsResult".
 */
export interface SessionPermissionOptionsResult {
  current: SessionPermission;
  default_mode: SessionPermission;
  /**
   * 打开交互会话时的初始选择，不用于更新已打开会话的权限。
   */
  initial_mode?: SessionPermission | null;
  modes: SandboxModeOption[];
  version: string;
}
/**
 * 计划批准参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPlanApproveParams".
 */
export interface SessionPlanApproveParams {
  /**
   * 用户明确确认当前审查中尚未核实的风险；与是否自动发出执行提示无关。
   */
  accept_risk?: PlanReviewAction | null;
  action: PlanAction;
  approval_snapshot?: string | null;
  /**
   * 批准产生执行提示时由 Core 直接在目标会话启动执行操作；默认 `true`。
   */
  auto_execute?: boolean;
  /**
   * `execute_new_session` 的目标会话引擎；缺省继承源会话引擎。
   * 其他动作下忽略。
   */
  execution_engine?: SessionEngine | null;
  /**
   * `execute_new_session` 的目标模型 selector（可为 Fusion 组合串）；缺省继承源会话当前模型。
   * 其他动作下忽略：原地执行与压缩执行始终使用源会话当前模型。
   */
  execution_model?: string | null;
  execution_strategy?: PlanStrategy | null;
  plan_id: string;
  session_id: string;
}
/**
 * 计划批准后的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPlanApproveResult".
 */
export interface SessionPlanApproveResult {
  auto_prompt?: string | null;
  /**
   * 会话引擎：模型与工具的交互形态。
   *
   * 引擎是会话级属性：`session/new` 或空白期（没有任何用户提示）的
   * `session/set_engine` 决定一次会话的引擎；会话跑过第一条用户提示后
   * [`SessionInfo::engine_locked`] 为真，引擎不能再改。
   *
   * plan 与 ask 不是引擎：plan 是叠加在任意引擎上的持久模式
   * （[`SessionInfo::plan_active`]，`session/plan_mode` 进出），ask 是
   * [`super::prompt::PromptParams::mode`] 声明的单次提示只读模式。
   */
  engine: "standard" | "ptc" | "clm_experimental";
  /**
   * 批准后 `session_id` 所指会话的 plan 状态。
   */
  plan_active: boolean;
  plan_markdown?: string | null;
  session_id: string;
  /**
   * 当 `auto_execute = true` 且 Core 已直接在目标会话启动执行时给出该操作 ID；前端不应重复发送 `session/prompt`。
   */
  started_operation_id?: string | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPlanContractParams".
 */
export interface SessionPlanContractParams {
  plan_ids?: string[];
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPlanContractResult".
 */
export interface SessionPlanContractResult {
  approvals: PlanApproval[];
  available: PlanStrategy[];
  planning_strategy: PlanStrategy;
  research?: PlanResearch | null;
  run?: PlanRun | null;
  sequence: number;
}
/**
 * 计划版本 diff 参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPlanDiffParams".
 */
export interface SessionPlanDiffParams {
  base_plan_id?: string | null;
  plan_id: string;
  session_id: string;
}
/**
 * 计划版本 diff 结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPlanDiffResult".
 */
export interface SessionPlanDiffResult {
  diff: ToolDiff1;
  plan_id: string;
  /**
   * 作为对比基准的上一版；`None` 表示这是首版。
   */
  previous_plan_id?: string | null;
}
/**
 * 一次文件变更的结构化 diff。
 *
 * 通常只含一个文件；`edit` 同时携带 `move` 时是两个（源 + 目标）。
 */
export interface ToolDiff1 {
  /**
   * 涉及的文件，按变更顺序排列。
   */
  files: ToolFileDiff[];
  /**
   * 变更超出上限被截断时为 `true`；此时 hunks 只覆盖前缀。
   */
  truncated: boolean;
}
/**
 * plan 模式切换参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPlanModeParams".
 */
export interface SessionPlanModeParams {
  /**
   * `true` 进入 plan，`false` 退出。
   */
  active: boolean;
  planning_strategy?: PlanStrategy | null;
  /**
   * 目标会话。
   */
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPlanReviewCancelParams".
 */
export interface SessionPlanReviewCancelParams {
  review_id: string;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPlanReviewParams".
 */
export interface SessionPlanReviewParams {
  focus?: string | null;
  /**
   * 仅覆盖本次审查（含复核与仲裁），省略时使用 plan_reviewer 角色配置。
   */
  model?: string | null;
  plan_id: string;
  session_id: string;
  supplement?: PlanReviewSupplement | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPlanReviewsParams".
 */
export interface SessionPlanReviewsParams {
  plan_id?: string | null;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPlanReviewsResult".
 */
export interface SessionPlanReviewsResult {
  /**
   * 当前项目新审查的默认模型（含思考等级）；`inherit` 表示跟随主会话，Fusion 取 Lead。
   */
  reviewer_model?: string | null;
  reviews: PlanReview[];
}
/**
 * 计划修订请求参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPlanReviseParams".
 */
export interface SessionPlanReviseParams {
  /**
   * 逐条批注；行号锚定在该计划版本的 markdown 上。
   */
  annotations: PlanAnnotation[];
  /**
   * 整体意见；与逐条批注一起发给模型。
   */
  note?: string | null;
  plan_id: string;
  session_id: string;
}
/**
 * 计划修订请求的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionPlanReviseResult".
 */
export interface SessionPlanReviseResult {
  /**
   * 会话引擎：模型与工具的交互形态。
   *
   * 引擎是会话级属性：`session/new` 或空白期（没有任何用户提示）的
   * `session/set_engine` 决定一次会话的引擎；会话跑过第一条用户提示后
   * [`SessionInfo::engine_locked`] 为真，引擎不能再改。
   *
   * plan 与 ask 不是引擎：plan 是叠加在任意引擎上的持久模式
   * （[`SessionInfo::plan_active`]，`session/plan_mode` 进出），ask 是
   * [`super::prompt::PromptParams::mode`] 声明的单次提示只读模式。
   */
  engine: "standard" | "ptc" | "clm_experimental";
  /**
   * 会话 plan 状态；修订要求它保持 `true`。
   */
  plan_active: boolean;
  /**
   * 由 core 生成的修订提示；前端按普通用户消息发送。
   */
  prompt: string;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionQueueParams".
 */
export interface SessionQueueParams {
  command: QueueCommand;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionQueueResult".
 */
export interface SessionQueueResult {
  /**
   * 仅列举时返回，与 items 一一对应。
   */
  previews?: string[];
  prompt?: QueuePrompt | null;
  queue: QueueSnapshot;
  /**
   * 未命中不代表请求未曾到达。
   */
  receipt?: QueueReceipt | null;
}
/**
 * `session/reask` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionReaskParams".
 */
export interface SessionReaskParams {
  /**
   * 重答落库后由 Core 直接原子接力 `retry`；默认 `true`。
   */
  auto_retry?: boolean;
  /**
   * 返回的历史条数；`Some(0)` 只取元信息，省略保持完整返回。
   */
  max_entries?: number | null;
  /**
   * 省略 todo、计划、子工具和目标正文；界面随后通过 `session/history` 获取完整状态。
   */
  omit_auxiliary?: boolean;
  /**
   * 目标会话。
   */
  session_id: string;
  /**
   * 要重新作答的 `ask` 工具调用 ID。
   */
  tool_call_id: string;
}
/**
 * `session/redo` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionRedoParams".
 */
export interface SessionRedoParams {
  /**
   * 前滚目标条目 ID（含该条目）；只接受最近一次回退截掉的尾部里的条目。
   */
  entry_id: string;
  /**
   * 返回的历史条数；`Some(0)` 只取元信息，省略保持完整返回。
   */
  max_entries?: number | null;
  /**
   * 省略 todo、计划、子工具和目标正文；界面随后通过 `session/history` 获取完整状态。
   */
  omit_auxiliary?: boolean;
  /**
   * 目标会话。
   */
  session_id: string;
}
/**
 * `session/regenerate_title` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionRegenerateTitleParams".
 */
export interface SessionRegenerateTitleParams {
  session_id: string;
}
/**
 * `session/rename` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionRenameParams".
 */
export interface SessionRenameParams {
  /**
   * 目标会话。
   */
  session_id: string;
  /**
   * 新标题。
   */
  title: string;
}
/**
 * `session/retry` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionRetryParams".
 */
export interface SessionRetryParams {
  /**
   * 目标会话；必须已经加载且当前没有进行中的提示。
   */
  session_id: string;
}
/**
 * `session/rewind` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionRewindParams".
 */
export interface SessionRewindParams {
  /**
   * 目标 transcript 消息 ID；用户消息本身不保留，会恢复到输入框。
   */
  entry_id: string;
  /**
   * 返回的历史条数；`Some(0)` 用于随后按页重载的界面，省略保持完整返回。
   */
  max_entries?: number | null;
  /**
   * 省略 todo、计划、子工具和目标正文；界面随后通过 `session/history` 获取完整状态。
   */
  omit_auxiliary?: boolean;
  /**
   * 目标会话。
   */
  session_id: string;
}
/**
 * 一个会话的命中：取它最近的几条匹配。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSearchHit".
 */
export interface SessionSearchHit {
  /**
   * 会话内命中，按条目时间从新到旧，最多 3 条。
   */
  matches: SessionSearchMatch[];
  session: SessionInfo3;
}
/**
 * 会话内的一条命中。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSearchMatch".
 */
export interface SessionSearchMatch {
  /**
   * 条目时间戳（毫秒）。
   */
  at_ms: number;
  /**
   * 命中条目的 transcript ID，可用于历史定位。
   */
  entry_id: string;
  /**
   * 命中消息的角色（`user`/`assistant` 等线上角色名）。
   */
  role: string;
  /**
   * 命中点前后的摘录（空白已折叠）。
   */
  snippet: string;
}
/**
 * 一条会话的元信息。
 */
export interface SessionInfo3 {
  /**
   * spawn 时选定的 agent preset 名；普通子代理与普通会话为 `None`。
   */
  agent_preset?: string | null;
  /**
   * 当前自主程度。
   */
  autonomy?: "default" | "dont_ask" | "unattended";
  /**
   * 创建时间的 UNIX 毫秒时间戳。
   */
  created_at_ms: number;
  /**
   * 工作目录。
   */
  cwd: string;
  /**
   * 有效委托深度：顶层会话为 0，直接子代理为 1。旧 header 未记录深度的
   * 子代理按 1 处理。
   */
  delegation_depth?: number;
  /**
   * 当前会话引擎。
   */
  engine?: "standard" | "ptc" | "clm_experimental";
  /**
   * 引擎是否已锁定：会话跑过第一条用户提示后为真，此后 `session/set_engine` 会被拒绝。
   */
  engine_locked?: boolean;
  /**
   * Fast Mode 开关；当前模型支持时请求带 `service_tier = "fast"`。
   */
  fast_mode?: boolean;
  /**
   * 消息回退分叉的来源会话 ID。**纯用户侧出身信息**：分叉在模型侧与普通会话
   * 完全一致，模型永远不会看到它。
   */
  forked_from?: string | null;
  /**
   * Plan 模式下的 Grill 访谈强度。
   *
   * 仅在 `plan_active == true` 时允许非 `Off`；退出或批准 Plan 时自动归零。
   * 切换回 `Off` 回归普通 Plan 默认要求（阻塞性歧义或重大影响决策仍应先用 `ask` 确认）。
   */
  grill?: "off" | "quick" | "balanced" | "deep";
  /**
   * 会话 ID，由 core 生成（如 `ses_7f3a`）。
   */
  id: string;
  /**
   * 锁投影；`None` 表示当前没有其它进程在该会话里跑提示。
   */
  lock?: SessionLockInfo | null;
  /**
   * 当前模型 ID。
   */
  model: string;
  /**
   * 父会话 ID：只有 `spawn_agent` 出来的子代理会话有，其余会话为 `None`。
   */
  parent_session_id?: string | null;
  /**
   * 待用户审阅的计划数（状态为 `PlanStatus::Submitted` 的计划）。
   */
  pending_plans?: number;
  /**
   * 会话命令执行权限。
   */
  permission?: ("full" | "workspace") | "yolo" | "workspace_only";
  /**
   * plan 模式是否激活；激活时本次各次提示按计划模式运行。
   */
  plan_active?: boolean;
  /**
   * 标题。
   */
  title: string;
  /**
   * 最近一次更新的 UNIX 毫秒时间戳。
   */
  updated_at_ms: number;
  /**
   * 受管工作树元信息；普通目录会话为 `None`。
   */
  worktree?: SessionWorktreeMeta | null;
}
/**
 * `session/search` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSearchParams".
 */
export interface SessionSearchParams {
  /**
   * 只搜某个工作目录下的会话；省略时搜全部。
   */
  cwd?: string | null;
  /**
   * 最多返回多少个会话；默认 20，上限 100。
   */
  limit?: number | null;
  /**
   * 搜索词；对消息 `Text` 块做大小写不敏感的子串匹配。
   */
  query: string;
}
/**
 * `session/search` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSearchResult".
 */
export interface SessionSearchResult {
  /**
   * 命中的会话，按 `session/list` 的 `updated_at_ms` 降序。
   */
  matches: SessionSearchHit[];
  /**
   * 命中数到达上限或扫描预算耗尽、更早的会话未扫描时为真。
   */
  truncated?: boolean;
}
/**
 * `session/set_autonomy` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSetAutonomyParams".
 */
export interface SessionSetAutonomyParams {
  autonomy: SessionAutonomy;
  session_id: string;
}
/**
 * `session/set_engine` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSetEngineParams".
 */
export interface SessionSetEngineParams {
  engine: SessionEngine;
  session_id: string;
}
/**
 * `session/set_fast_mode` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSetFastModeParams".
 */
export interface SessionSetFastModeParams {
  enabled: boolean;
  session_id: string;
}
/**
 * `session/set_grill` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSetGrillParams".
 */
export interface SessionSetGrillParams {
  /**
   * 当会话尚未进入持久 Plan 模式且 `intensity != Off` 时，在单次 RPC 内原子切入 Plan 再设置强度；
   * 任一校验失败时零副作用（不残留 `plan_active = true`）。
   */
  enter_plan?: boolean;
  intensity: GrillIntensity;
  session_id: string;
}
/**
 * `session/set_model` 的参数：按选择器切换会话模型。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSetModelParams".
 */
export interface SessionSetModelParams {
  /**
   * 目标模型容不下当前上下文时执行的动作；缺省 [`SessionModelOverflowAction::Switch`]。
   */
  overflow?: "switch" | "compact" | "ask";
  /**
   * 模型选择器（`config/get` 返回的 `ModelInfo::id`，或 core 接受的别名）。
   */
  selector: string;
  /**
   * 目标会话。
   */
  session_id: string;
}
/**
 * `session/set_model` 的结果。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSetModelResult".
 */
export interface SessionSetModelResult {
  /**
   * 已切换但压缩失败的原因；`None` 表示没压缩或压缩成功。
   */
  compaction_error?: string | null;
  /**
   * 本次检查出的容量缺口；`None` 表示目标模型装得下。
   */
  overflow?: ModelSwitchOverflow | null;
  session: SessionInfo4;
}
/**
 * 一条会话的元信息。
 */
export interface SessionInfo4 {
  /**
   * spawn 时选定的 agent preset 名；普通子代理与普通会话为 `None`。
   */
  agent_preset?: string | null;
  /**
   * 当前自主程度。
   */
  autonomy?: "default" | "dont_ask" | "unattended";
  /**
   * 创建时间的 UNIX 毫秒时间戳。
   */
  created_at_ms: number;
  /**
   * 工作目录。
   */
  cwd: string;
  /**
   * 有效委托深度：顶层会话为 0，直接子代理为 1。旧 header 未记录深度的
   * 子代理按 1 处理。
   */
  delegation_depth?: number;
  /**
   * 当前会话引擎。
   */
  engine?: "standard" | "ptc" | "clm_experimental";
  /**
   * 引擎是否已锁定：会话跑过第一条用户提示后为真，此后 `session/set_engine` 会被拒绝。
   */
  engine_locked?: boolean;
  /**
   * Fast Mode 开关；当前模型支持时请求带 `service_tier = "fast"`。
   */
  fast_mode?: boolean;
  /**
   * 消息回退分叉的来源会话 ID。**纯用户侧出身信息**：分叉在模型侧与普通会话
   * 完全一致，模型永远不会看到它。
   */
  forked_from?: string | null;
  /**
   * Plan 模式下的 Grill 访谈强度。
   *
   * 仅在 `plan_active == true` 时允许非 `Off`；退出或批准 Plan 时自动归零。
   * 切换回 `Off` 回归普通 Plan 默认要求（阻塞性歧义或重大影响决策仍应先用 `ask` 确认）。
   */
  grill?: "off" | "quick" | "balanced" | "deep";
  /**
   * 会话 ID，由 core 生成（如 `ses_7f3a`）。
   */
  id: string;
  /**
   * 锁投影；`None` 表示当前没有其它进程在该会话里跑提示。
   */
  lock?: SessionLockInfo | null;
  /**
   * 当前模型 ID。
   */
  model: string;
  /**
   * 父会话 ID：只有 `spawn_agent` 出来的子代理会话有，其余会话为 `None`。
   */
  parent_session_id?: string | null;
  /**
   * 待用户审阅的计划数（状态为 `PlanStatus::Submitted` 的计划）。
   */
  pending_plans?: number;
  /**
   * 会话命令执行权限。
   */
  permission?: ("full" | "workspace") | "yolo" | "workspace_only";
  /**
   * plan 模式是否激活；激活时本次各次提示按计划模式运行。
   */
  plan_active?: boolean;
  /**
   * 标题。
   */
  title: string;
  /**
   * 最近一次更新的 UNIX 毫秒时间戳。
   */
  updated_at_ms: number;
  /**
   * 受管工作树元信息；普通目录会话为 `None`。
   */
  worktree?: SessionWorktreeMeta | null;
}
/**
 * `session/set_permission` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSetPermissionParams".
 */
export interface SessionSetPermissionParams {
  /**
   * 清空本会话已积累的沙盒路径/命令授权；模式变化时 core 也会自动清空。
   */
  clear_grants?: boolean;
  permission: SessionPermission;
  /**
   * 来自同一目录的权限查询；Web 创建和切换时必填。
   */
  policy_version?: string | null;
  session_id: string;
}
/**
 * 媒体裁剪只作用于指定会话。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionShakeMediaParams".
 */
export interface SessionShakeMediaParams {
  session_id: string;
}
/**
 * 本次移除的媒体数。没有新增媒体时返回零，不写入记录。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionShakeMediaResult".
 */
export interface SessionShakeMediaResult {
  removed: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionSubscriptionLaggedParams".
 */
export interface SessionSubscriptionLaggedParams {
  epoch: number;
  expected_seq: number;
  latest_seq: number;
  session_id: string;
  subscription_id: string;
}
/**
 * `session/tools`：返回当前会话下一轮请求的工具定义。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionToolsParams".
 */
export interface SessionToolsParams {
  session_id: string;
}
/**
 * `session/unload` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionUnloadParams".
 */
export interface SessionUnloadParams {
  /**
   * 目标会话。
   */
  session_id: string;
}
/**
 * `session/unlock` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionUnlockParams".
 */
export interface SessionUnlockParams {
  /**
   * 兼容字段：旧前端曾用它强夺他人锁。新语义下 core 只释放本进程持有的租约，
   * 传 `true` 也不会跨进程抢占；别人持有时返回 `-32015`。
   */
  force: boolean;
  /**
   * 目标会话。
   */
  session_id: string;
}
/**
 * 一条代理间消息的来源元信息；随消息条目持久化。
 */
export interface AgentMessageMeta1 {
  /**
   * 落库条目只可能是 `Injected` 或 `Woken`。
   */
  delivery: "injected" | "woken" | "failed";
  from_id: string;
  from_title: string;
}
/**
 * 同一模型响应返回的一批工具调用。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolBatchCall".
 */
export interface ToolBatchCall {
  /**
   * 工具名。
   */
  name: string;
  /**
   * 调用 ID。
   */
  tool_call_id: string;
}
/**
 * 本轮临时身份到权威调用身份的映射。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolPreviewResolution".
 */
export interface ToolPreviewResolution {
  preview_id: string;
  tool_call_id: string;
}
/**
 * 一条工具执行结果。
 */
export interface ToolResult1 {
  /**
   * 结果文本；多模态结果由 core 转成文本描述后传入。
   */
  content: string;
  /**
   * 结果携带的图片。Anthropic 原生随 tool_result 传递；Chat / Responses 的
   * tool 角色只收文本，编码器会把图片转成紧随其后的 user 消息。
   * 仅允许 [`ImageSource::Base64`]：URL 来源对 tool 结果无意义。
   */
  images?: ImageSource[];
  /**
   * 是否为失败结果（Anthropic 有对应字段，其余协议由 core 拼进文本）。
   */
  is_error: boolean;
  /**
   * 对应的 [`ToolCall::id`]。
   */
  tool_call_id: string;
}
/**
 * 一条对话消息。
 *
 * 角色与内容块合法组合（编码器在历史完整性校验中强制执行）：
 *
 * | 角色 | 允许的内容块 |
 * |---|---|
 * | `System` / `Developer` | `Text` |
 * | `User` | `Text`、`Image`、`Media` |
 * | `Assistant` | `Text`、`Reasoning`、`ToolCall` |
 * | `Tool` | 恰好一个 `ToolResult` |
 * | `Custom` | `Text` |
 */
export interface Message3 {
  /**
   * 内容块，顺序即线上顺序（Anthropic 下与线上块顺序一致）。
   */
  content: ContentPart[];
  /**
   * 消息角色。
   */
  role: "System" | "Developer" | "User" | "Assistant" | "Tool" | "Custom";
}
/**
 * token 用量。
 */
export interface Usage3 {
  /**
   * 写入提示缓存的输入 token 数（Anthropic 专有）。
   */
  cache_creation_input_tokens?: number | null;
  /**
   * 命中提示缓存的输入 token 数。
   */
  cached_input_tokens?: number | null;
  /**
   * 完整输入 token 数，含缓存命中与缓存写入部分。
   */
  input_tokens: number;
  /**
   * 输出 token 数。
   */
  output_tokens: number;
  /**
   * 思维链 token 数。
   */
  reasoning_tokens?: number | null;
  /**
   * 上游给出的总量；缺失时为 `None`。
   */
  total_tokens?: number | null;
}
/**
 * 一轮 goal 续跑的持久化标记：写进该轮用户消息条目，回放时按它累计
 * `GoalView::rounds_started`。与 [`crate::methods::agent::AgentMessageMeta`] 同层，
 * 标注该条用户消息由内核自动触发。
 */
export interface GoalRoundMeta1 {
  /**
   * 本轮归属的目标 ID（CAS 身份的一半）。
   */
  goal_id: string;
  /**
   * 预约本轮时的目标 revision；目标被编辑后旧轮即失效。
   */
  revision: number;
  /**
   * 本轮序号（从 1 起；无上限，只作展示与门槛判定）。
   */
  round: number;
}
/**
 * 一个任务的快照。
 */
export interface JobInfo1 {
  command: string;
  /**
   * 模型给 bash 调用写的一句话说明。
   */
  description?: string | null;
  /**
   * 结束时的总耗时；运行中为 `None`。
   */
  duration_ms?: number | null;
  /**
   * 仅 `exited` 时可能有值；被信号杀死时为 `None`。
   */
  exit_code?: number | null;
  job_id: string;
  lifecycle: JobLifecycle;
  /**
   * 完整日志的 `artifact://jobs/...` URI。
   */
  log_uri: string;
  origin: JobOrigin;
  /**
   * 输出超过日志上限，中段被丢弃（保留开头与结尾）。
   */
  output_elided: boolean;
  /**
   * 仅非主动停止且非超时的信号终止时有值（规范信号名如 `"SIGTERM"`、`"SIGKILL"`）。
   */
  signal?: string | null;
  /**
   * 连续无输出或重复输出达到 `tools.bash.stall_after_secs`，任务可能停滞。
   */
  stalled: boolean;
  started_at_ms: number;
  status: JobStatus;
  /**
   * 发起它的 bash 工具调用；前端用它把任务挂到对应的工具卡片上。
   */
  tool_call_id: string;
}
/**
 * 一处「本地请求值 ≠ 上游回显值」。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "UpstreamFieldMismatch".
 */
export interface UpstreamFieldMismatch {
  /**
   * 被改写的字段。
   */
  field: "model" | "effort";
  /**
   * 上游回显的值。
   */
  reported: string;
  /**
   * 本地写入请求的值。
   */
  requested: string;
}
/**
 * 疑似上游路由异常或模型降智的实验性检测提醒（仅供前端展示与静音，不进入模型上下文）。
 */
export interface DegradationNoticeInfo1 {
  /**
   * 用户是否已手动忽略当前这一波提醒。
   */
  dismissed?: boolean;
  /**
   * 展开 `Details` 展示的详细数值证据。
   */
  evidence?: string[];
  /**
   * 触发该提醒时的模型选择器。
   */
  model: string;
  /**
   * 命中的检测通道（如 `"upstream_tokens"`、`"behavior_loop"`）。
   */
  signals?: string[];
  /**
   * 折叠态单行展示的核心指标简写。
   */
  summary: string;
  /**
   * 同一波异常的稳定标识；后续升级证据与点击 Dismiss 均按此 ID 原地关联。
   */
  wave_id: string;
}
/**
 * `session/update` 的参数（协议 2.0 封装：带订阅身份、epoch、单调 seq 与可选操作 ID）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionUpdateParams".
 */
export interface SessionUpdateParams {
  /**
   * 会话 runtime 代际；runtime 重建时递增。
   */
  epoch: number;
  /**
   * 操作相关事件携带 Core 分配的操作 ID。
   */
  operation_id?: string | null;
  /**
   * 同 epoch 内严格递增的事件序号。
   */
  seq: number;
  /**
   * 会话 ID。
   */
  session_id: string;
  /**
   * 目标订阅 ID。
   */
  subscription_id: string;
  /**
   * 本次更新。
   */
  update:
    | {
        summary: SwarmSummary;
        type: "swarm_changed";
      }
    | {
        activity?: string | null;
        member: string;
        swarm_id: string;
        type: "swarm_activity_changed";
      }
    | {
        at_ms: number;
        body: string;
        entry_id: string;
        meta: SwarmWakeMeta;
        type: "swarm_wake";
      }
    | {
        agent: AgentInfo;
        type: "agent_started";
      }
    | {
        agent_id: string;
        auto_recovering?: boolean;
        last_message?: string | null;
        retry_at_ms?: number | null;
        status: AgentStatus;
        suspend_reason?: SuspendReasonKind | null;
        type: "agent_status_changed";
      }
    | {
        /**
         * 消息正文。
         */
        body: string;
        meta: AgentMessageMeta1;
        type: "agent_message";
      }
    | {
        at_ms: number;
        body: string;
        entry_id: string;
        meta: AgentResultMeta;
        type: "agent_result";
      }
    | {
        agent_id?: string | null;
        prompt_id: string;
        type: "fusion_wait";
      }
    | {
        pending: boolean;
        type: "fusion_pending_changed";
      }
    | {
        /**
         * 提示 ID。
         */
        prompt_id: string;
        /**
         * 进度行。
         */
        rows: ToolProgressRow[];
        /**
         * 调用 ID，与 [`SessionUpdate::ToolFinished`] 配对。
         */
        tool_call_id: string;
        type: "tool_progress";
      }
    | {
        /**
         * 批次 ID。
         */
        batch_id: string;
        /**
         * 批次内的调用，保持模型返回顺序。
         */
        calls: ToolBatchCall[];
        /**
         * 提示 ID。
         */
        prompt_id: string;
        type: "tool_batch_started";
      }
    | {
        /**
         * 开始时间的 UNIX 毫秒时间戳。
         */
        at_ms: number;
        /**
         * 实际使用的模型 ID。
         */
        model: string;
        /**
         * prompt ID。
         */
        prompt_id: string;
        type: "prompt_started";
        /**
         * 该次提示写入的用户消息 entry ID；retry、后台唤醒或非用户消息为 `None`。
         */
        user_entry_id?: string | null;
      }
    | {
        /**
         * 正文或思考块的稳定展示 ID，跨增量、运行态快照与最终响应保持一致。
         */
        block_id?: string | null;
        /**
         * assistant 增量。
         */
        delta:
          | {
              /**
               * 增量文本。
               */
              delta: string;
              type: "text";
            }
          | {
              /**
               * 增量文本。
               */
              delta: string;
              type: "reasoning";
            }
          | {
              type: "usage";
              usage: Usage;
            };
        /**
         * prompt ID。
         */
        prompt_id: string;
        type: "assistant_delta";
      }
    | {
        name?: string | null;
        preview: ToolPreviewContent;
        preview_id: string;
        prompt_id: string;
        tool_call_id?: string | null;
        type: "tool_preview";
      }
    | {
        calls: ToolPreviewResolution[];
        prompt_id: string;
        type: "tool_previews_resolved";
      }
    | {
        prompt_id: string;
        servers: string[];
        type: "mcp_connecting";
      }
    | {
        prompt_id: string;
        type: "provider_waiting";
        wait?: LiveProviderWait | null;
      }
    | {
        prompt_id: string;
        type: "generation_started";
      }
    | {
        prompt_id: string;
        type: "generation_discarded";
      }
    | {
        /**
         * 即将执行的尝试序号（含首次）；缺省表示旧 core 未提供。
         */
        attempt?: number | null;
        /**
         * 本次重试预算允许的最大尝试次数。
         */
        max_attempts?: number | null;
        message: string;
        prompt_id: string;
        /**
         * 单行精简失败原因（不含倒计时与多行诊断）。
         */
        reason?: string | null;
        /**
         * 距下次重试的等待毫秒数；缺省视为 0（旧 core 未提供时立即倒数到零）。
         */
        retry_in_ms?: number;
        type: "generation_retry";
      }
    | {
        command: BashCommand;
        tool_call_id: string;
        type: "bash_started";
      }
    | {
        /**
         * 参数 JSON 原文：core 实际执行的那一份，前端直接展示。
         */
        arguments: string;
        /**
         * 工具名。
         */
        name: string;
        /**
         * 父调用 ID；`Some` 表示这是 `execute` 沙盒里发起、以该调用为父的嵌套调用。
         */
        parent_tool_call_id?: string | null;
        /**
         * prompt ID。
         */
        prompt_id: string;
        /**
         * 调用 ID，与后续 [`SessionUpdate::ToolFinished`] 配对。
         */
        tool_call_id: string;
        type: "tool_started";
      }
    | {
        approval?: ApprovalSummary | null;
        /**
         * 参数 JSON 原文；与 [`SessionUpdate::ToolStarted`] 同源，供前端补建缺席的调用块。
         */
        arguments: string;
        /**
         * 文件变更的结构化 diff；仅 `edit` / `write` 成功时由 core 给出，
         * 授权弹窗与 transcript 的 diff 渲染都以此为准。
         */
        diff?: ToolDiff | null;
        /**
         * 界面展示用的结果原文（保留终端着色等控制序列）；`None` 表示与 `result` 相同。
         */
        display?: string | null;
        /**
         * 执行耗时毫秒；`None` 表示不计时。
         */
        duration_ms?: number | null;
        /**
         * 工具名；与 [`SessionUpdate::ToolStarted`] 同源，前端补建缺席的调用块时据此命名。
         */
        name: string;
        /**
         * 父调用 ID；与 [`SessionUpdate::ToolStarted`] 同源。
         */
        parent_tool_call_id?: string | null;
        /**
         * prompt ID。
         */
        prompt_id: string;
        result: ToolResult1;
        /**
         * 工具执行终态。
         */
        status: "completed" | "error" | "denied" | "cancelled";
        /**
         * 调用 ID。
         */
        tool_call_id: string;
        type: "tool_finished";
      }
    | {
        /**
         * prompt ID。
         */
        prompt_id: string;
        /**
         * 授权请求 ID。
         */
        request_id: string;
        /**
         * 相关调用 ID。
         */
        tool_call_id: string;
        type: "permission_requested";
      }
    | {
        /**
         * 前端选中的选项；`None` 表示前端没给选择（未注册处理器、选项非法、连接中断），core 按拒绝处理。
         */
        option_id?: string | null;
        /**
         * prompt ID。
         */
        prompt_id: string;
        /**
         * 授权请求 ID。
         */
        request_id: string;
        type: "permission_resolved";
      }
    | {
        /**
         * 结束原因。
         */
        finish_reason:
          | "Stop"
          | "StopSequence"
          | "Length"
          | "ToolCalls"
          | "ContentFilter"
          | "Refusal"
          | "PauseTurn"
          | "Cancelled"
          | "Interrupted"
          | "LoopDetected"
          | "MaxTurns"
          | {
              Other: string;
            };
        message: Message3;
        /**
         * prompt ID。
         */
        prompt_id: string;
        type: "prompt_finished";
        usage: Usage3;
      }
    | {
        message: string;
        prompt_id: string;
        terminal: boolean;
        /**
         * 瞬态过程提醒（如等待首字节超时）；一旦开始输出、重试或结束应由前端自动移除。
         */
        transient?: boolean;
        type: "guard_notice";
      }
    | {
        /**
         * 稳定错误码（`E_PLUGIN_*`）。
         */
        code: string;
        /**
         * 失败原因。
         */
        message: string;
        /**
         * 插件名。
         */
        plugin: string;
        type: "plugin_notice";
      }
    | {
        /**
         * 新标题。
         */
        title: string;
        type: "title_changed";
      }
    | {
        /**
         * 新的锁投影；`None` 表示锁已释放。
         */
        lock?: SessionLockInfo | null;
        type: "lock_changed";
      }
    | {
        permission: SessionPermission;
        type: "permission_changed";
      }
    | {
        engine: SessionEngine;
        type: "engine_changed";
      }
    | {
        autonomy: SessionAutonomy;
        type: "autonomy_changed";
      }
    | {
        active: boolean;
        type: "plan_mode_changed";
      }
    | {
        intensity: GrillIntensity;
        type: "grill_changed";
      }
    | {
        decisions: GrillDecision[];
        type: "grill_decisions_updated";
      }
    | {
        model: string;
        type: "model_changed";
      }
    | {
        enabled: boolean;
        type: "fast_mode_changed";
      }
    | {
        /**
         * 变更后的当前目标投影。
         */
        goal?: GoalView | null;
        type: "goal_changed";
      }
    | {
        boost?: BoostSummary | null;
        type: "boost_changed";
      }
    | {
        turbo: TurboSummary;
        type: "turbo_changed";
      }
    | {
        /**
         * 写入会话的正文。
         */
        body: string;
        meta: GoalRoundMeta1;
        type: "goal_round_message";
      }
    | {
        phases: TodoPhase[];
        type: "todo_changed";
      }
    | {
        /**
         * 仍未完成的待办数。
         */
        open_items: number;
        /**
         * prompt ID。
         */
        prompt_id: string;
        type: "todo_reminder";
      }
    | {
        plan: PlanInfo;
        type: "plan_submitted";
      }
    | {
        plan: PlanInfo;
        type: "plan_updated";
      }
    | {
        review: PlanReviewSummary;
        type: "plan_review_updated";
      }
    | {
        conclusion: PlanImpossible;
        type: "plan_impossible";
      }
    | {
        type: "context_compaction_started";
      }
    | {
        duration_ms?: number | null;
        /**
         * 与历史投影同一条 checkpoint 的 ID，用于快照和实时事件去重。
         */
        entry_id?: string | null;
        /**
         * 本次是否由模型重新生成了摘要；`false` 表示只裁剪了历史（`shake`）。
         */
        full: boolean;
        method: string;
        /**
         * 本次摘要使用的模型选择器；纯本地裁剪或旧服务端省略。
         */
        model?: string | null;
        /**
         * 逐阶段 token 变化；旧服务端与无操作的压缩省略。
         */
        stages?: CompactStage[];
        tokens_after: number;
        tokens_before: number;
        type: "context_compacted";
      }
    | {
        /**
         * 失败原因。
         */
        message: string;
        type: "context_compaction_failed";
      }
    | {
        job: JobInfo;
        type: "job_started";
      }
    | {
        job: JobInfo;
        type: "job_updated";
      }
    | {
        job_id: string;
        /**
         * 最后几行输出（整段替换，不是增量）。
         */
        tail: string;
        tool_call_id: string;
        type: "job_output";
      }
    | {
        job: JobInfo;
        type: "job_finished";
      }
    | {
        /**
         * 写入时间的 UNIX 毫秒时间戳。
         */
        at_ms: number;
        /**
         * 通知原文（含 `<system-reminder>` 外壳）。
         */
        body: string;
        /**
         * 对应 transcript entry ID。
         */
        entry_id: string;
        job: JobInfo1;
        type: "job_notified";
      }
    | {
        deadline: string;
        /**
         * Codex 在客户端计时，不代表上游已确认托管时钟。
         */
        local?: boolean;
        prompt_id: string;
        type: "persistent_deadline";
      }
    | {
        /**
         * 每一处不一致；至少一项（空列表没有任何意义，core 不会发送）。
         */
        fields: UpstreamFieldMismatch[];
        /**
         * prompt ID。
         */
        prompt_id: string;
        type: "upstream_mismatch";
      }
    | {
        /**
         * 写入时间的 UNIX 毫秒时间戳。
         */
        at_ms: number;
        /**
         * 对应的会话日志条目 ID。
         */
        entry_id: string;
        notice: DegradationNoticeInfo1;
        type: "degradation_notice";
      }
    | {
        type: "degradation_dismissed";
        wave_id: string;
      }
    | {
        /**
         * 已写入会话的用户消息 entry ID；缺失时为 `None`。
         */
        entry_id?: string | null;
        /**
         * core 分配的 steering ID。
         */
        id: number;
        /**
         * 已写入会话的正文文本；图片消息可能为空。
         */
        text: string;
        type: "steering_applied";
      }
    | {
        message: string;
        prompt_id: string;
        retryable: boolean;
        type: "error";
      }
    | {
        replayed_tools: boolean;
        type: "prompt_rewound";
      }
    | {
        state: BrowserStateSnapshot;
        type: "browser_state_changed";
      }
    | {
        hint: BrowserActionHint;
        type: "browser_action_hint";
      }
    | {
        kind: OperationKind;
        operation_id: string;
        prompt_id?: string | null;
        started_at_ms: number;
        type: "operation_started";
      }
    | {
        outcome: OperationOutcomeSummary;
        type: "operation_finished";
      }
    | {
        operation_id?: string | null;
        type: "main_slot_changed";
      }
    | {
        queue: QueueSnapshot;
        type: "queue_changed";
      }
    | {
        entry: TranscriptEntry;
        type: "user_message_committed";
      }
    | {
        entry: TranscriptEntry;
        prompt_id: string;
        type: "assistant_response_committed";
      }
    | {
        reason: HistoryResetReason;
        type: "history_reset";
      }
    | {
        interaction: PendingInteraction;
        type: "interaction_requested";
      }
    | {
        interaction_id: string;
        operation_id: string;
        resolution: InteractionResolution;
        source_session_id: string;
        type: "interaction_resolved";
      }
    | {
        operation_id: string;
        question?: string | null;
        request_id: number;
        type: "btw_event";
        update: BtwUpdate;
      }
    | {
        detail?: string | null;
        done?: boolean;
        error?: string | null;
        phase: string;
        type: "worktree_prepare_progress";
      }
    | {
        cwd: string;
        type: "worktree_changed";
        worktree?: SessionWorktreeMeta | null;
      }
    | {
        type: "session_unloaded";
      };
}
/**
 * `session/usage` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionUsageParams".
 */
export interface SessionUsageParams {
  /**
   * 目标会话。
   */
  session_id: string;
}
/**
 * 当前会话的模型用量与全部模型总和
 * （会话自身 + 未被回退孤立的全部后代会话）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SessionUsageResult".
 */
export interface SessionUsageResult {
  /**
   * 按来源与模型选择器排序的明细（会话自身、sidekick、普通子代理）。
   */
  models: ModelUsageSummary[];
  /**
   * 根会话当前蜂群明细，包含已经移除的成员，不重复计入 total。
   */
  swarm?: SwarmUsage | null;
  /**
   * 工具执行耗时之和，单位为毫秒；手动 bash 与嵌套子调用不计入。
   */
  tool_ms?: number;
  total: ModelUsageSummary1;
}
/**
 * 本群的会话用量子集，不与整棵会话树的合计相加。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmUsage".
 */
export interface SwarmUsage {
  members: SwarmMemberUsage[];
  swarm_id: string;
  total: ModelUsageSummary;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmMemberUsage".
 */
export interface SwarmMemberUsage {
  /**
   * 按实际计费模型分开，换模前的请求仍按原价计算。
   */
  models: ModelUsageSummary[];
  name: string;
  total: ModelUsageSummary;
}
/**
 * 一个模型在当前会话中的累计用量。
 */
export interface ModelUsageSummary1 {
  /**
   * 每次模型请求从开始到结束的耗时之和，单位为毫秒。
   */
  active_ms: number;
  /**
   * 缓存写入的输入 token；上游不提供时为 `None`。
   */
  cache_creation_input_tokens?: number | null;
  /**
   * 缓存命中的输入 token；上游不提供时为 `None`。
   */
  cached_input_tokens?: number | null;
  /**
   * 模型请求次数。
   */
  calls: number;
  /**
   * 上游失败的请求次数，含自动重试前的失败，不含用户取消。
   */
  failed_calls?: number;
  /**
   * 首 token 之后的生成总时长，单位为毫秒；只统计上报了首 token 的请求。
   */
  gen_ms?: number;
  /**
   * 输入 token 总数，包含缓存命中与缓存写入部分。
   */
  input_tokens: number;
  /**
   * 模型选择器。
   */
  model: string;
  /**
   * 输出 token 总数。
   */
  output_tokens: number;
  /**
   * 服务端按「手动配置 → 在线价格目录」解析出的模型单价（美元 / 百万 token）；
   * 使已从当前配置移除的历史模型也能准确计算费用。
   */
  pricing?: ModelPricing | null;
  /**
   * 思考 token；上游不提供时为 `None`。
   */
  reasoning_tokens?: number | null;
  /**
   * 这行用量属于会话自身还是后代会话；自身用量序列化时省略。
   */
  source?: "session" | "sidekick" | "subagent";
  /**
   * 上报了首 token 的请求数；平均 TTFT 用它做分母，失败请求与非流式请求不计入。
   */
  ttft_calls?: number;
  /**
   * 首 token 等待（TTFT）总时长，单位为毫秒；只统计上报了首 token 的请求。
   */
  ttft_ms?: number;
  /**
   * 无法判定成败的旧日志请求数。
   */
  unknown_calls?: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ShellCheckParams".
 */
export interface ShellCheckParams {
  cwd?: string | null;
  mode?: SessionPermission | null;
  /**
   * 只有准备展示提示的交互前端才领取一次提醒。
   */
  notify?: boolean;
  /**
   * 用户主动复检时跳过内存与磁盘缓存。
   */
  refresh?: boolean;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ShellCheckResult".
 */
export interface ShellCheckResult {
  report?: ShellReport | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ShellReport".
 */
export interface ShellReport {
  detail?: string | null;
  path: string;
  runtime_version?: string | null;
  shell: string;
  show_prompt: boolean;
  status: ShellCheckStatus;
}
/**
 * 当前目录采用的触发摘要。按单条目录描述估算，未计入全局预算裁剪。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SkillCompression".
 */
export interface SkillCompression {
  summary: string;
  tokens_after: number;
  tokens_before: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SkillInfo".
 */
export interface SkillInfo {
  /**
   * 只返回与当前触发信息匹配的摘要；description 始终为源文件描述。
   */
  compression?: SkillCompression | null;
  description: string;
  /**
   * 正文已加载；目录可用不等于正文已进入上下文。
   */
  loaded: boolean;
  model_invocable: boolean;
  name: string;
  /**
   * SKILL.md 的真实路径，草稿也可通过文件面板查看。
   */
  path: string;
  source: string;
}
/**
 * skill 目录索引变化通知；客户端据此刷新列表与补全数据。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SkillsChanged".
 */
export interface SkillsChanged {}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SkillsCompactParams".
 */
export interface SkillsCompactParams {
  action?: "missing" | "force" | "cleanup" | "clear";
  cwd?: string | null;
  model?: string | null;
  /**
   * 已有会话使用其模型与目录；留空时只使用草稿参数，不创建会话。
   */
  session_id?: string | null;
}
/**
 * 读取已有会话或草稿工作区的技能目录，不创建会话。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SkillsListParams".
 */
export interface SkillsListParams {
  cwd?: string | null;
  session_id?: string | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SkillsListResult".
 */
export interface SkillsListResult {
  skills: SkillInfo[];
}
/**
 * Steering 在下一安全工具边界加入当前提示；队列由前端等待前一次提示完成后提交。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SteerParams".
 */
export interface SteerParams {
  input: InputPart[];
  session_id: string;
  target_operation_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SteerResult".
 */
export interface SteerResult {
  accepted: boolean;
  /**
   * 接受后由 core 分配的稳定 ID；前端据此撤回仍在 steering 队列里的消息。
   *
   * 旧核心不返回该字段，新前端仍可正常处理；新核心的 accepted 结果总是带 ID。
   */
  id?: number | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmBoard".
 */
export interface SwarmBoard {
  channels: SwarmChannel[];
  decisions: SwarmEvidence[];
  error?: string | null;
  goal: string;
  /**
   * 可选的一句话目标副标题，供总览 Goal 卡片简洁展示。
   */
  goal_summary?: string | null;
  /**
   * 可选的分组（Thread）一句话目标摘要（键为 `group` 名），供总览 Thread 卡片直接展示。
   */
  group_summaries?: {
    [k: string]: string;
  };
  max_members: number;
  members: SwarmMember[];
  /**
   * 当前项目可供按类型选模的全局角色引用（如 `role:explore`），只在看板查询时填充。
   */
  model_roles?: string[];
  models: {
    [k: string]: string;
  };
  /**
   * 只读投影的最近几条消息摘要，不参与已读游标。
   */
  recent?: SwarmEvidence[];
  summary: SwarmSummary;
  warnings: string[];
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmChannel".
 */
export interface SwarmChannel {
  archived: boolean;
  name: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmEvidence".
 */
export interface SwarmEvidence {
  seq: number;
  text: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmMember".
 */
export interface SwarmMember {
  acceptance: string;
  activity?: string | null;
  brief: string;
  channels: string[];
  dependencies: string;
  done?: boolean;
  fork?: string | null;
  group: string;
  /**
   * 协调者没有任务类型；首批草案的任务成员在批准前没有会话。
   */
  kind?: SwarmKind | null;
  /**
   * 只读投影的该成员最近一条有效发帖摘要与序号，不推进已读游标。
   */
  last_post?: SwarmEvidence | null;
  mentions_only: boolean;
  model: string;
  name: string;
  next_model?: string | null;
  posts: number;
  processed: number;
  proposed_model?: string | null;
  queued?: boolean;
  reason?: string | null;
  recruiter: string;
  session_id?: string | null;
  source: string;
  status: SwarmStatus;
  steps: number;
  suspended: boolean;
  /**
   * 可选的一句话短任务标题，用于总览与成员列表，避免直接截断长简报。
   */
  task_title?: string | null;
  tokens: number;
  unread: number;
  waiting_since: number;
  /**
   * 群内稳定任务标识；缺省沿用共享检出。
   */
  workspace?: string | null;
  writes: string[];
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmCleanupItem".
 */
export interface SwarmCleanupItem {
  branch: string;
  changes: string[];
  disk_bytes: number;
  id: string;
  path: string;
  reason: string;
  status: string;
  task: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmControlParams".
 */
export interface SwarmControlParams {
  action: SwarmAction;
  session_id: string;
  swarm_id: string;
  version: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmMessage".
 */
export interface SwarmMessage {
  at_ms: number;
  author: string;
  /**
   * 是否为成员启动时的自动简报帖；历史日志未记录该字段时默认为 `false`。
   */
  brief?: boolean;
  broadcast: boolean;
  channel: string;
  control: boolean;
  recipients: string[];
  screenshot?: string | null;
  seq: number;
  text: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmMessagesParams".
 */
export interface SwarmMessagesParams {
  author?: string | null;
  before?: number | null;
  channel?: string | null;
  export?: SwarmReplay | null;
  limit?: number | null;
  recipient?: string | null;
  screenshots?: boolean;
  search?: string | null;
  seq?: number | null;
  session_id?: string;
  since?: number | null;
  swarm_id?: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmReplay".
 */
export interface SwarmReplay {
  broadcast: boolean;
  hide_idle: boolean;
  hive: boolean;
  realtime: boolean;
  speed: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmMessagesResult".
 */
export interface SwarmMessagesResult {
  gif?: string | null;
  messages: SwarmMessage[];
  more: boolean;
  /**
   * 同时指定 screenshots 与 seq 才返回这条消息对应的已验证位图。
   */
  preview?: string | null;
  summary: SwarmSummary;
}
/**
 * 随会话通知一起下发；关闭看板时不需要再拉名册。人数包含协调者和辅助成员。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmPulse".
 */
export interface SwarmPulse2 {
  interrupted: number;
  members: number;
  queued: number;
  /**
   * 未移除的非辅助工蜂数量；历史日志未记录该字段时为 `None`，冷投影按 `members > 1` 回退。
   */
  workers?: number | null;
  working: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmStartParams".
 */
export interface SwarmStartParams {
  input: InputPart[];
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmViewParams".
 */
export interface SwarmViewParams {
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmViewResult".
 */
export interface SwarmViewResult {
  board?: SwarmBoard | null;
  read_only: boolean;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "SwarmWorktreeOwner".
 */
export interface SwarmWorktreeOwner {
  session_id: string;
  state: string;
  swarm_id: string;
  task: string;
  transferred: boolean;
}
/**
 * 工具定义。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "ToolDef".
 */
export interface ToolDef {
  /**
   * 工具用途描述。
   */
  description?: string | null;
  /**
   * 工具名。
   */
  name: string;
  /**
   * 参数的 JSON Schema 对象。
   */
  parameters: {
    [k: string]: unknown;
  };
  /**
   * 是否启用工具 schema 严格模式（OpenAI Chat / Responses 与 Anthropic 支持；未指定时不强制开启）。
   */
  strict?: boolean | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TurboControlParams".
 */
export interface TurboControlParams {
  action: TurboAction;
  session_id: string;
  task_id: string;
  version: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TurboStartParams".
 */
export interface TurboStartParams {
  input: InputPart[];
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TurboViewParams".
 */
export interface TurboViewParams {
  candidate?: string | null;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "TurboViewResult".
 */
export interface TurboViewResult {
  detail?: string | null;
  turbo?: TurboSummary | null;
}
/**
 * 撤回一条尚未被 core 写入会话的 steering 消息。
 *
 * 消息只有在下一轮请求前 drain 时才算真正写入；写入之后撤回返回
 * `removed: false`，前端应保留该消息在转写中的位置。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "UnsteerParams".
 */
export interface UnsteerParams {
  id: number;
  session_id: string;
  target_operation_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "UnsteerResult".
 */
export interface UnsteerResult {
  removed: boolean;
}
/**
 * token 用量。
 *
 * `input_tokens` 已做跨协议归一化，恒为完整输入量（含缓存命中与缓存写入部分）；
 * 其余字段保持上游原始语义：
 *
 * | 字段 | Chat 来源 | Anthropic 来源 | Responses 来源 | Gemini 来源 |
 * |---|---|---|---|---|
 * | `input_tokens` | `prompt_tokens` | `input_tokens` + 缓存字段折入 | `input_tokens` | `promptTokenCount` + `toolUsePromptTokenCount` |
 * | `output_tokens` | `completion_tokens` | `output_tokens` | `output_tokens` | `candidatesTokenCount` + `thoughtsTokenCount` |
 * | `total_tokens` | `total_tokens` | 无对应字段 | `total_tokens` | `totalTokenCount` |
 * | `cached_input_tokens` | `prompt_tokens_details.cached_tokens` | `cache_read_input_tokens` | `input_tokens_details.cached_tokens` | `cachedContentTokenCount` |
 * | `cache_creation_input_tokens` | 无 | `cache_creation_input_tokens` | 无 | 无 |
 * | `reasoning_tokens` | `completion_tokens_details.reasoning_tokens` | `output_tokens_details.thinking_tokens` | `output_tokens_details.reasoning_tokens` | `thoughtsTokenCount` |
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "Usage".
 */
export interface Usage4 {
  /**
   * 写入提示缓存的输入 token 数（Anthropic 专有）。
   */
  cache_creation_input_tokens?: number | null;
  /**
   * 命中提示缓存的输入 token 数。
   */
  cached_input_tokens?: number | null;
  /**
   * 完整输入 token 数，含缓存命中与缓存写入部分。
   */
  input_tokens: number;
  /**
   * 输出 token 数。
   */
  output_tokens: number;
  /**
   * 思维链 token 数。
   */
  reasoning_tokens?: number | null;
  /**
   * 上游给出的总量；缺失时为 `None`。
   */
  total_tokens?: number | null;
}
/**
 * 按维度清理一次性提醒已读指纹的掩码。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebDismissedAlertClearMask".
 */
export interface WebDismissedAlertClearMask {
  outcome?: boolean;
  plan?: boolean;
  swarm?: boolean;
}
/**
 * 单会话一次性提醒（终态异常/取消、蜂群暂停/中断/草案、待审计划）的已读消隐指纹。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebDismissedAlerts".
 */
export interface WebDismissedAlerts {
  outcome?: string | null;
  outcome_at_ms?: number | null;
  outcome_kind?: string | null;
  plan?: string | null;
  swarm?: string | null;
}
/**
 * `config_home()/web-session-meta.json` 持久化的侧栏会话工作流状态（带硬上限与自动裁剪）。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebSessionMeta".
 */
export interface WebSessionMeta {
  dismissed_alerts?: {
    [k: string]: WebDismissedAlerts;
  };
  /**
   * 明确手动排序的工作区；其余 `order_by_cwd` 仅为旧版快照，不参与默认排序。
   */
  manual_order_cwds?: string[];
  order_by_cwd?: {
    [k: string]: string[];
  };
  recent_workspaces?: string[];
  /**
   * 各工作区 Todo 分区的手动顺序；独立于常规会话的 `order_by_cwd` / `manual_order_cwds`。
   */
  todo_order_by_cwd?: {
    [k: string]: string[];
  };
  todos?: string[];
  unread?: string[];
  workspace_order?: string[];
}
/**
 * 一份带版本戳的侧栏会话元数据文档。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebSessionMetaDocument".
 */
export interface WebSessionMetaDocument {
  /**
   * `web-session-meta.json` 是否已存在；`false` 时前端可将旧版 localStorage 数据一次性迁入。
   */
  exists: boolean;
  /**
   * 文件内容的版本戳（供去重）。
   */
  revision: string;
  state: WebSessionMeta;
}
/**
 * `web/session_meta` 的参数：空对象。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebSessionMetaGetParams".
 */
export interface WebSessionMetaGetParams {}
/**
 * `web/session_meta_patch` 的增量合并参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebSessionMetaPatchParams".
 */
export interface WebSessionMetaPatchParams {
  /**
   * 追加尚未记录的工作区路径到 `recent_workspaces` 尾部。
   */
  add_recent_workspaces?: string[];
  /**
   * 按维度清理一次性提醒已读指纹。
   */
  clear_dismissed_alerts?: {
    [k: string]: WebDismissedAlertClearMask;
  };
  /**
   * 按维度合并一次性提醒已读指纹（不覆盖同会话其他维度）。
   */
  merge_dismissed_alerts?: {
    [k: string]: WebDismissedAlerts;
  };
  /**
   * 配合 `prune_live_cwd_by_id` 一并裁剪已失效工作区路径（保留存活会话目录与手动目录）。
   */
  prune_keep_workspaces?: string[] | null;
  /**
   * 若为 `Some`，按当前存活 `session_id -> cwd` 裁剪失效会话记录。
   */
  prune_live_cwd_by_id?: {
    [k: string]: string;
  } | null;
  /**
   * 移除指定会话的全部元数据记录。
   */
  remove_sessions?: string[];
  /**
   * 保存指定工作区的手动会话顺序；空数组表示恢复按最近更新时间排序。
   */
  set_manual_order_by_cwd?: {
    [k: string]: string[];
  };
  /**
   * 迁入旧版会话顺序快照，不覆盖已确认的手动顺序。
   */
  set_order_by_cwd?: {
    [k: string]: string[];
  };
  /**
   * 保存指定工作区 Todo 分区的手动顺序；空数组或不足两条时清除该工作区的 Todo 手动顺序。
   */
  set_todo_order_by_cwd?: {
    [k: string]: string[];
  };
  /**
   * 设置会话手动 Todo：`true` 标记，`false` 清除。
   */
  set_todos?: {
    [k: string]: boolean;
  };
  /**
   * 设置会话未读标记：`true` 标未读，`false` 清除未读。
   */
  set_unread?: {
    [k: string]: boolean;
  };
  /**
   * 若为 `Some`，整体替换 `workspace_order`（空数组表示重置为默认顺序）。
   */
  set_workspace_order?: string[] | null;
}
/**
 * `web.toml` 的内容：字段名与 `tui.toml` 的对应项保持同一套词汇。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebState".
 */
export interface WebState {
  /**
   * 会话运行中按 Enter：`steering` 并入当前提示，`interrupt` 先停下再提问。
   */
  active_submit?: "steering" | "interrupt";
  /**
   * 会话栏按会话活动自动排列工作区，不覆盖手动顺序。
   */
  auto_sort_workspaces?: boolean;
  /**
   * 对话正文与输入框的最大列宽档位。
   */
  chat_width?: "standard" | "wide" | "full";
  /**
   * 代码、编辑器与终端等宽字体偏好：空串跟随系统等宽；支持 `uploaded:<id>` 或自定义字体族。
   */
  code_font_family?: string;
  /**
   * 代码块、文件编辑器与终端的等宽字号（px，11–20）。
   */
  code_font_size?: number;
  /**
   * 输入框状态条上下文占用指示器的样式。
   */
  context_indicator?: "classic" | "percent" | "pie" | "zones" | "level";
  /**
   * 界面与正文字体偏好：空串跟随系统无衬线；支持 `serif`、`mono`、`uploaded:<id>` 或自定义字体族。
   */
  font_family?: string;
  /**
   * 界面基准字号（px，12–20），全局各级字号按比例联动。
   */
  font_size?: number;
  /**
   * ↑/↓ 输入历史的范围。仅同步偏好，历史正文保存在当前浏览器。
   */
  history_scope?: "off" | "workspace" | "global";
  /**
   * 后台中弹出需要处理的授权/提问时，发一条系统通知。
   */
  notify?: boolean;
  /**
   * 会话命令执行权限。
   */
  permission?: ("full" | "workspace") | "yolo" | "workspace_only";
  /**
   * 运行中互换 Enter 与 Ctrl+Enter：`true` 时 Enter 排队，Ctrl+Enter 按 `active_submit` 发送。
   */
  queue_on_enter?: boolean;
  /**
   * 全局画板默认视觉风格预设（Agent 出图与手动开画板共用）。
   */
  sketch_style?: "hand_drawn" | "clean" | "blueprint";
  /**
   * 允许在主对话中渲染可编辑矢量画板 `sketch` 代码块，并向模型暴露内置 `vector-sketch` skill。
   */
  sketches?: boolean;
  /**
   * 界面主题；`system` 跟随系统明暗。
   */
  theme?: "system" | "light" | "dark";
  /**
   * 思考块的显示档位：隐藏只留标题行，简略显示末尾预览，完整显示全文。
   */
  thinking_detail?: "hidden" | "brief" | "full";
  /**
   * 工具块的显示档位：隐藏只留标题行，简略按工具给少量预览，完整显示全部输出。
   */
  tool_detail?: "hidden" | "brief" | "full";
  /**
   * 开启后向顶层 WebUI 会话的系统提示词追加可视化倾向提醒，按复杂度引导选用 Mermaid、矢量画板或 HTML 组件。
   */
  visual_boost?: boolean;
  /**
   * 允许在主对话中渲染交互式 `widget` 代码块，并向模型暴露内置 `generative-ui` skill。
   */
  widgets?: boolean;
  /**
   * 工作过程的自动折叠范围。`previous` 在发送下一条用户消息时收起当前轮。
   */
  work_collapse?: "never" | "previous" | "all";
  /**
   * 侧栏「工作区」里用户手动添加的目录，按添加先后排列。
   */
  workspaces?: string[];
}
/**
 * 一份带版本戳的状态文档。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebStateDocument".
 */
export interface WebStateDocument {
  /**
   * `web.toml` 是否已存在；`false` 时前端可以把旧版 localStorage 数据迁上来。
   */
  exists: boolean;
  /**
   * 文件内容的版本戳；`web/state_save` 必须带上最新读到的值。
   */
  revision: string;
  state: WebState;
}
/**
 * `web/state` 的参数：空对象。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebStateGetParams".
 */
export interface WebStateGetParams {}
/**
 * `web/state_save` 的参数。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WebStateSaveParams".
 */
export interface WebStateSaveParams {
  /**
   * 最近一次 `web/state` 返回的 `revision`；不一致时 core 拒绝写入。
   */
  revision: string;
  state: WebState;
}
/**
 * 当前工作目录。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceGitBranchParams".
 */
export interface WorkspaceGitBranchParams {
  cwd: string;
}
/**
 * 目录是否处于 Git 仓库中及当前 HEAD 概要。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceGitBranchResult".
 */
export interface WorkspaceGitBranchResult {
  /**
   * 当前分支名；游离头指针（detached）或非仓库时为 `None`，空仓库（unborn）为初始分支名。
   */
  branch?: string | null;
  /**
   * 是否处于游离头指针状态（detached HEAD）。
   */
  detached?: boolean;
  /**
   * HEAD 短提交哈希；空仓库或非仓库时为 `None`。
   */
  head_oid?: string | null;
  /**
   * 仓库根目录（canonical/toplevel）；非仓库时为 `None`。
   */
  root?: string | null;
  /**
   * 是否为尚未有首次提交的空仓库（unborn HEAD）。
   */
  unborn?: boolean;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceGitBranchesParams".
 */
export interface WorkspaceGitBranchesParams {
  cwd: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceGitBranchesResult".
 */
export interface WorkspaceGitBranchesResult {
  /**
   * 同仓库下正在运行 prompt / 子代理 / 后台任务的会话标题列表。
   */
  busy_sessions?: string[];
  /**
   * 当前分支名；detached HEAD 时为 `None`，unborn 时为初始分支名。
   */
  current?: string | null;
  /**
   * 是否处于 detached HEAD。
   */
  detached?: boolean;
  /**
   * HEAD 短提交哈希；unborn 或非仓库时为 `None`。
   */
  head_oid?: string | null;
  /**
   * 正在进行中的仓库操作（存在时禁止切分支）。
   */
  in_progress?: GitOperation | null;
  /**
   * 是否处于 Git 仓库中。
   */
  in_repo: boolean;
  /**
   * 本地分支（当前分支置顶，其余按提交时间降序）。
   */
  local?: GitBranchEntry[];
  /**
   * 远程分支（已过滤 `* /HEAD` 符号引用）。
   */
  remote?: GitRemoteBranchEntry[];
  /**
   * 仓库根目录；非仓库时为 `None`。
   */
  root?: string | null;
  status: GitWorktreeStatus1;
  /**
   * 是否为尚无提交的空仓库。
   */
  unborn?: boolean;
}
/**
 * 工作区未提交/未跟踪/冲突摘要。
 */
export interface GitWorktreeStatus1 {
  /**
   * 未解决冲突（unmerged）的条目数。
   */
  conflicted: number;
  /**
   * 已暂存（index）的变更条目数。
   */
  staged: number;
  /**
   * 工作区未暂存的已跟踪变更条目数。
   */
  unstaged: number;
  /**
   * 未跟踪文件/目录条目数。
   */
  untracked: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceGitSwitchParams".
 */
export interface WorkspaceGitSwitchParams {
  /**
   * 目标分支名：`create=true` 时为新分支名；`remote=true` 时为远程引用短名（如 `origin/feat`）。
   */
  branch: string;
  /**
   * 基于当前 HEAD 新建并切换分支（未提交更改会无损带入新分支）。
   */
  create?: boolean;
  cwd: string;
  /**
   * 脏工作区处理策略。
   */
  dirty?: "check" | "stash" | "carry";
  /**
   * 目标是否为远程跟踪分支（`create=true` 时忽略）。
   */
  remote?: boolean;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceSwarmCleanupParams".
 */
export interface WorkspaceSwarmCleanupParams {
  action: SwarmCleanupAction;
  ids: string[];
  session_id: string;
  token?: string | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceSwarmCleanupResult".
 */
export interface WorkspaceSwarmCleanupResult {
  items: SwarmCleanupItem[];
  token?: string | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceWorktreeCleanParams".
 */
export interface WorkspaceWorktreeCleanParams {
  /**
   * 存在未合并提交时是否同时强制删除本地分支（`git branch -D`）。
   */
  delete_unmerged_branch?: boolean;
  /**
   * 工作树存在未提交改动或未合并提交时是否强制移除。
   */
  force?: boolean;
  /**
   * 仅在干净时释放目录，始终保留分支（包括未合并分支）。
   */
  preserve_branch?: boolean;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceWorktreeCleanResult".
 */
export interface WorkspaceWorktreeCleanResult {
  removed_branch: boolean;
  removed_dir: boolean;
  session: SessionInfo;
  /**
   * 若仍有其他 fork 会话引用同一工作树，返回剩余引用数且本次不删目录。
   */
  shared_remaining?: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceWorktreeGcParams".
 */
export interface WorkspaceWorktreeGcParams {
  all_repos?: boolean;
  cwd?: string | null;
  /**
   * 为 `true` 时仅预览可回收列表与预计释放字节数，不修改磁盘。
   */
  dry_run?: boolean;
  /**
   * 为 `true` 时也包括未过宽限期的空工作树，其他回收条件不变。
   */
  include_unexpired_clean?: boolean;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceWorktreeGcResult".
 */
export interface WorkspaceWorktreeGcResult {
  dry_run: boolean;
  freed_bytes: number;
  removed_ids?: string[];
  skipped_count: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceWorktreeListParams".
 */
export interface WorkspaceWorktreeListParams {
  /**
   * 为 `true` 时返回全部仓库的受管工作树；为 `false` 时仅返回 `cwd` 所属仓库。
   */
  all_repos?: boolean;
  /**
   * 目标工作目录（用于定位当前仓库与探测文件系统 CoW 能力）。
   */
  cwd?: string | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceWorktreeListResult".
 */
export interface WorkspaceWorktreeListResult {
  /**
   * 当前工作目录所在文件系统是否支持 CoW Reflink（供设置面板展示）。
   */
  cow_supported?: boolean | null;
  /**
   * 简短文件系统/能力标签（如 `APFS CoW`、`Btrfs/XFS CoW`、`Offline fallback`）。
   */
  fs_label?: string | null;
  repo_root?: string | null;
  warnings?: WorktreeWarnings;
  worktrees?: WorktreeEntry[];
}
/**
 * 工作树数量、磁盘占用和可回收空间。
 */
export interface WorktreeWarnings {
  attention_count?: number;
  cleanable_bytes?: number;
  cleanable_count: number;
  disk_exceeded: boolean;
  disk_limit_bytes: number;
  last_gc_bytes?: number;
  last_gc_count?: number;
  last_gc_ms?: number;
  orphan_count: number;
  repo_count: number;
  repo_count_exceeded: boolean;
  repo_limit: number;
  total_disk_bytes: number;
}
/**
 * 全域管理面板中的一条受管工作树状态快照。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorktreeEntry".
 */
export interface WorktreeEntry {
  /**
   * 相对基线分支领先的提交数。
   */
  ahead: number;
  /**
   * 工作树干净、空闲、未标记保留，且已合并或没有领先基线的提交。此项不检查宽限期。
   */
  auto_clean_eligible: boolean;
  auto_gc?: boolean;
  base_branch: string;
  /**
   * 相对基线分支落后的提交数。
   */
  behind: number;
  branch: string;
  /**
   * 工作区经核实干净，可在保留分支的条件下移除目录。
   */
  can_release?: boolean;
  cleanup_error?: string | null;
  created_at_ms: number;
  /**
   * 估算磁盘占用字节数（排除外部 symlink 目标）。
   */
  disk_bytes: number;
  /**
   * 磁盘工作树目录是否仍存在。
   */
  exists: boolean;
  id: string;
  kept?: boolean;
  last_active_ms: number;
  /**
   * 是否有会话或其他进程占用工作树。
   */
  locked: boolean;
  /**
   * 创建后有新提交，且已确认合入基线。
   */
  merged: boolean;
  /**
   * 是否没有关联会话。
   */
  orphan: boolean;
  path: string;
  repo_root: string;
  sessions?: WorktreeSessionRef[];
  status: GitWorktreeStatus2;
  swarm?: SwarmWorktreeOwner | null;
}
/**
 * 关联到某个受管工作树的会话引用摘要。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorktreeSessionRef".
 */
export interface WorktreeSessionRef {
  locked?: boolean;
  running?: boolean;
  session_id: string;
  title: string;
  updated_at_ms: number;
}
/**
 * 工作区 Git 脏状态计数。
 */
export interface GitWorktreeStatus2 {
  /**
   * 未解决冲突（unmerged）的条目数。
   */
  conflicted: number;
  /**
   * 已暂存（index）的变更条目数。
   */
  staged: number;
  /**
   * 工作区未暂存的已跟踪变更条目数。
   */
  unstaged: number;
  /**
   * 未跟踪文件/目录条目数。
   */
  untracked: number;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceWorktreeOpenParams".
 */
export interface WorkspaceWorktreeOpenParams {
  base_branch: string;
  /**
   * 新分支名，留空时自动命名。
   */
  branch?: string | null;
  confirmation?: WorktreeOpenConfirmation | null;
  remote?: boolean;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorktreeOpenConfirmation".
 */
export interface WorktreeOpenConfirmation {
  /**
   * 选中文件的 `copy_id`，空列表表示只切换工作树。
   */
  copy_ids: string[];
  /**
   * 来自最近一次预览；基线或本会话的文件清单变化后须重新确认。
   */
  revision: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorktreeOpenFile".
 */
export interface WorktreeOpenFile {
  /**
   * 绑定路径和文件状态。与基线冲突或不支持复制时不提供。
   */
  copy_id?: string | null;
  path: string;
  /**
   * 本会话的工具记录包含此路径，不表示文件中的所有改动都来自本会话。
   */
  recorded: boolean;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceWorktreePrepareActionParams".
 */
export interface WorkspaceWorktreePrepareActionParams {
  action: WorktreePrepareDecision;
  session_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceWorktreePrepareActionResult".
 */
export interface WorkspaceWorktreePrepareActionResult {
  /**
   * 是否已回滚并删除该会话与工作树。
   */
  deleted?: boolean;
  /**
   * 非回滚删除时返回更新后的会话元信息。
   */
  session?: SessionInfo | null;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceWorktreeRecreateParams".
 */
export interface WorkspaceWorktreeRecreateParams {
  session_id: string;
  /**
   * 为 `true` 时直接切回主仓库目录继续；为 `false` 时基于原分支（或原基线）重建工作树。
   */
  switch_to_main?: boolean;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceWorktreeRecreateResult".
 */
export interface WorkspaceWorktreeRecreateResult {
  session: SessionInfo;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceWorktreeRemoveParams".
 */
export interface WorkspaceWorktreeRemoveParams {
  delete_unmerged_branch?: boolean;
  force?: boolean;
  /**
   * 仅修改保留策略，不删除任何资源。
   */
  keep?: boolean | null;
  preserve_branch?: boolean;
  repo_root: string;
  worktree_id: string;
}
/**
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorkspaceWorktreeRemoveResult".
 */
export interface WorkspaceWorktreeRemoveResult {
  affected_sessions?: string[];
  removed_branch: boolean;
  removed_dir: boolean;
}
/**
 * 工作树数量、磁盘占用和可回收空间。
 *
 * This interface was referenced by `ProtocolTypes`'s JSON-Schema
 * via the `definition` "WorktreeWarnings".
 */
export interface WorktreeWarnings1 {
  attention_count?: number;
  cleanable_bytes?: number;
  cleanable_count: number;
  disk_exceeded: boolean;
  disk_limit_bytes: number;
  last_gc_bytes?: number;
  last_gc_count?: number;
  last_gc_ms?: number;
  orphan_count: number;
  repo_count: number;
  repo_count_exceeded: boolean;
  repo_limit: number;
  total_disk_bytes: number;
}
