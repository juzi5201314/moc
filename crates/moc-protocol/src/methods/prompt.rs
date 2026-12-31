//! 提示方法：`session/prompt`、`session/retry` 与 `session/cancel`。
//!
//! # 概念
//!
//! | 单位 | 边界 | 业内其他名字 |
//! | --- | --- | --- |
//! | **提示**（prompt，即一次用户消息） | 一次用户消息 → 代理主动停止，即一次 `session/prompt` 调用 | OpenAI Agents SDK `Task`/`Runner.run`；Assistants `Run`；Codex v1 规范文档 `Task` |
//! | **轮**（turn） | 一次提示内的一次模型请求 + 该响应引发的工具调用批次 | Claude Agent SDK 明文叫 `turn`（*"Each full cycle is one turn"*、`max_turns` = "Maximum tool-use round trips"）；OpenAI Agents SDK `TurnSpanData`/`max_turns`；Codex v1 规范文档 `Turn`；Assistants `RunStep`；LangChain `iteration` |
//! | **模型请求** | 一次 SSE 流（`moc-llm` 的一次调用，可能因重试/压缩重发） | 上游 API 的一次调用 |
//!
//! 内层选 `turn` 是跟随 Claude Agent SDK 与 OpenAI Agents SDK 的用法。但 `turn` 在业内
//! 是**反义**的，读外部文档时不要直接对号入座：Codex 现网（`TurnStarted`/`TurnComplete`
//! 事件，wire tag 出于兼容串行化成 `task_*`）与「多轮对话」的通用语义把它用在外层，
//! 外层改称 `Task`/`Run`。moc 的外层因此另名 `prompt`——与 `session/prompt` 同词根。
//!
//! 一次提示可包含任意多轮，每一轮都会重新请求模型并把工具结果回灌，直到模型不再发起
//! 工具调用（或控制类工具要求收尾）为止——这就是「代理主动停止」。轮数默认无上限：
//! `length` 截断不结束提示，而是在同一次提示内自动续写（见 `max_length_continues`）；
//! 本地重复内容检测（`loop_detected`）与单次提示的 `max_turns` 上限会强制结束提示。
//! 因此**提示**是模式、取消、只读约束、计时与上下文压缩的作用域单位：`PromptStarted` / `PromptFinished`
//! 各只发一次，[`PromptResult::finish_reason`] 是提示级终态（可能取
//! `Other("compacted")` 这类非上游取值）。
//!
//! `session/prompt` 是**长请求**：它挂起到该提示结束才返回 [`PromptResult`]，过程中的
//! 全部增量通过 `session/update` 通知先行推送。因此前端渲染策略是
//! 「先按通知流式渲染，收到响应后用它替换成权威版本」——[`PromptResult::message`]
//! 与 `session/update` 里 `prompt_finished.message` 逐字段相同，两者可互换校验。
//!
//! `session/cancel` 由协议层自答（查提示注册表并 trip 取消令牌，不进入 core），
//! 但仍可能被并发门禁以 busy 拒绝。获准后 trip 令牌不等待出站队列或 core 的模型请求；
//! 「即时」仅指不排在出站队列后面。取消操作是幂等的：获准时若没有进行中的提示，
//! 返回 `cancelled = false` 且整体成功。

use serde::{Deserialize, Serialize};

use crate::method::{ClientRequest, Method};
use crate::{FinishReason, ImageDetail, ImageSource, Message, Usage};

/// 单次提示的执行模式：仅约束该次 `session/prompt`，提示结束即失效。
///
/// 模式与 [`super::session::SessionEngine`] 引擎正交：引擎在会话级锁定，
/// 模式仅收紧该次提示的工具权限，不写入会话日志，也不推送变更事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PromptMode {
    /// 只读问答：写工具与执行工具在该次提示内全部拒绝。
    Ask,
}

/// `session/prompt`：跑一次提示（一次用户消息 → 代理停止）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionPrompt;

/// `session/retry`：不追加任何用户消息，按会话现有上下文重跑一次提示。
///
/// 与 [`SessionPrompt`] 共用提示注册表、取消令牌和提示级更新（`prompt_started` /
/// `prompt_finished` 等）；区别只在输入：`retry` 不落库任何用户消息，直接把当前
/// transcript 原样再请求一次模型——即使最后一条不是用户消息。
/// 前提是会话已有上下文且最近一次回合未正常结束：正常结束的回合没有可重试的内容。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionRetry;

/// `session/cancel`：取消该会话进行中的提示。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionCancel;

/// `session/pause`：温和休眠整棵会话工作树（主提示、子代理与目标续跑）以便后续恢复。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionPause;

/// `session/prompt` 的参数。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PromptParams {
    /// 目标会话。
    pub session_id: String,
    /// 本条用户消息的输入；多模态按顺序排列。
    pub input: Vec<InputPart>,
    /// 仅对该次提示生效的执行模式；`None` 使用会话当前模式（plan 模式照常生效）。
    ///
    /// 供 `/ask` 这类单条只读问答使用：core 据此收紧该次 `session/prompt`
    /// 的工具权限，结束后不持久化，也不推送事件。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<PromptMode>,
    /// 在同一主操作槽与提示锁内先原子进入持久 plan 模式，再执行本条提示；
    /// 冲突或输入校验失败时零副作用（不改写 `plan_active`）。
    /// 与 `mode: Some(PromptMode::Ask)` 互斥，同时传入时由 Core 拒绝。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enter_plan: bool,
    /// 在同一主操作槽与提示锁内创建并激活会话持久目标，再以本条用户消息执行首轮；
    /// 冲突、已有未完成目标或目标正文为空时零副作用（不写用户消息与 `GoalChange`）。
    /// 与 `mode: Some(PromptMode::Ask)`、`enter_plan` 及活跃 `grill` 互斥。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enter_goal: bool,
    /// 在 plan 模式下（或配合 `enter_plan = true`）原子设定本次启动的 Grill 访谈强度。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grill: Option<super::plan::GrillIntensity>,
    /// 本条输入是代理间消息：携带来源元信息，写入 `Entry::Message.agent`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_message: Option<super::agent::AgentMessageMeta>,
    /// 本条输入是一轮 goal 续跑：携带来源元信息，写入 `Entry::Message.goal`。
    /// 只由 core 内部的续轮驱动设置，前端不直接传。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_round: Option<super::session::GoalRoundMeta>,
    /// 单次提示的模型请求轮数上限：达到后停止继续请求，以
    /// [`crate::FinishReason::MaxTurns`] 结束。`None` 表示无限制（默认）。
    /// 仅约束该次 `session/prompt`，不持久化。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
}

/// `session/retry` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionRetryParams {
    /// 目标会话；必须已经加载且当前没有进行中的提示。
    pub session_id: String,
}

/// 一段用户输入。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputPart {
    /// 文本。
    Text {
        /// 正文。
        text: String,
    },
    /// 图片；core 按自己的策略投影成 `moc-llm` 的 [`crate::ContentPart::Image`]。
    Image {
        /// 图片来源。
        source: ImageSource,
        /// 精度提示；`None` 交给上游默认。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<ImageDetail>,
        /// 草稿里引用这张图的 `#N`。排队期间其他消息可能先提交，最终编号由会话分配。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        number: Option<usize>,
    },
    /// 按路径引用文件，正文用 `#<name>` 指代；模型启用对应音视频输入时附带媒体内容。
    File {
        /// core 所在机器上的绝对路径（可用 `~` 开头）。
        path: String,
        /// 本条消息内的引用名（不含 `#`），正文以 `#<name>` 引用。
        name: String,
    },
}

crate::methods::tagged_de::impl_tagged_deserialize!(
    InputPart,
    tag = "type",
    deny_unknown = false,
    variants = [
        "text" => Text { text: req },
        "image" => Image { source: req, detail: opt, number: opt },
        "file" => File { path: req, name: req },
    ]
);

/// 一次提示的终态。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PromptResult {
    /// 会话 ID。
    pub session_id: String,
    /// 提示 ID；由 core 生成，对协议层不透明。
    pub prompt_id: String,
    /// 权威 assistant 消息；与 `prompt_finished.message` 相同。
    pub message: Message,
    /// 结束原因。
    pub finish_reason: FinishReason,
    /// token 用量。
    pub usage: Usage,
}

/// `session/cancel` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionCancelParams {
    /// 目标会话。
    pub session_id: String,
    /// 定向取消的目标操作 ID；省略时取消该会话当前主操作。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

/// `session/cancel` 的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionCancelResult {
    /// 是否真的取消了进行中的提示。
    pub cancelled: bool,
}

/// `session/pause` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPauseParams {
    /// 目标会话 ID。
    pub session_id: String,
}

/// `session/pause` 的结果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionPauseResult {
    /// 主会话是否有进行中的提示被休眠挂起。
    pub paused_prompt: bool,
    /// 被休眠挂起的子代理数量。
    pub paused_agents: u32,
    /// 休眠前被终止的后台命令任务数量。
    pub terminated_jobs: u32,
}

impl Method for SessionPrompt {
    const NAME: &'static str = "session/prompt";
    type Params = PromptParams;
    type Result = PromptResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionPrompt {}

impl Method for SessionRetry {
    const NAME: &'static str = "session/retry";
    type Params = SessionRetryParams;
    type Result = PromptResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionRetry {}

impl Method for SessionCancel {
    const NAME: &'static str = "session/cancel";
    type Params = SessionCancelParams;
    type Result = SessionCancelResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionCancel {}

impl Method for SessionPause {
    const NAME: &'static str = "session/pause";
    type Params = SessionPauseParams;
    type Result = SessionPauseResult;
    crate::method::json_codec!();
}

impl ClientRequest for SessionPause {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ContentPart, Role};
    use serde_json::json;

    #[test]
    fn prompt_params_shape() {
        let params = PromptParams {
            session_id: "ses_7f3a".into(),
            input: vec![InputPart::Text {
                text: "看一下 README".into(),
            }],
            mode: None,
            enter_plan: false,
            enter_goal: false,
            grill: None,
            agent_message: None,
            goal_round: None,
            max_turns: None,
        };
        assert_eq!(
            serde_json::to_value(&params).expect("可序列化"),
            json!({
                "session_id": "ses_7f3a",
                "input": [{ "type": "text", "text": "看一下 README" }]
            })
        );
        // 模式覆盖仅在显式指定时序列化；缺省时省略该字段。
        let ask = PromptParams {
            mode: Some(PromptMode::Ask),
            ..params.clone()
        };
        assert_eq!(
            serde_json::to_value(&ask).expect("可序列化")["mode"],
            json!("ask")
        );
        let plan = PromptParams {
            enter_plan: true,
            ..params.clone()
        };
        assert_eq!(
            serde_json::to_value(&plan).expect("可序列化")["enter_plan"],
            json!(true)
        );
        let goal = PromptParams {
            enter_goal: true,
            ..params
        };
        assert_eq!(
            serde_json::to_value(&goal).expect("可序列化")["enter_goal"],
            json!(true)
        );
        let decoded = serde_json::from_value::<PromptParams>(json!({
            "session_id": "ses_7f3a",
            "input": [{ "type": "text", "text": "看一下 README" }]
        }))
        .expect("可反序列化");
        assert_eq!(decoded.mode, None);
        assert!(!decoded.enter_plan);
        assert!(!decoded.enter_goal);
        let image = InputPart::Image {
            source: ImageSource::Url("https://example.com/a.png".into()),
            detail: Some(ImageDetail::High),
            number: None,
        };
        assert_eq!(
            serde_json::to_value(&image).expect("可序列化"),
            json!({
                "type": "image",
                "source": { "Url": "https://example.com/a.png" },
                "detail": "high"
            })
        );
        // 未知 type 必须报错（前端忽略未知更新的前提是「不认识就整条丢弃」）
        assert!(serde_json::from_value::<InputPart>(json!({ "type": "video" })).is_err());
        assert!(serde_json::from_value::<PromptParams>(json!({ "session_id": "s" })).is_err());
    }

    #[test]
    fn retry_params_shape() {
        let params = SessionRetryParams {
            session_id: "ses_7f3a".into(),
        };
        assert_eq!(
            serde_json::to_value(&params).expect("可序列化"),
            json!({ "session_id": "ses_7f3a" })
        );
        // 重试不接受输入：多带任何字段都必须被拒绝，而不是静默忽略。
        assert!(
            serde_json::from_value::<SessionRetryParams>(json!({
                "session_id": "ses_7f3a",
                "input": [{ "type": "text", "text": "继续" }]
            }))
            .is_err()
        );
        assert!(serde_json::from_value::<SessionRetryParams>(json!({})).is_err());
    }

    #[test]
    fn prompt_result_shape() {
        let mut usage = Usage {
            input_tokens: 12,
            output_tokens: 3,
            ..Usage::default()
        };
        usage.total_tokens = None;
        let result = PromptResult {
            session_id: "ses_7f3a".into(),
            prompt_id: "prompt_1".into(),
            message: Message {
                role: Role::Assistant,
                content: crate::message_content![ContentPart::Text("好的".into())],
            },
            finish_reason: FinishReason::Stop,
            usage,
        };
        assert_eq!(
            serde_json::to_value(&result).expect("可序列化"),
            json!({
                "session_id": "ses_7f3a",
                "prompt_id": "prompt_1",
                "message": { "role": "Assistant", "content": [{ "Text": "好的" }] },
                "finish_reason": "Stop",
                "usage": {
                    "input_tokens": 12,
                    "output_tokens": 3,
                    "total_tokens": null,
                    "cached_input_tokens": null,
                    "cache_creation_input_tokens": null,
                    "reasoning_tokens": null
                }
            })
        );
        let round_trip: PromptResult =
            serde_json::from_value(serde_json::to_value(&result).expect("可序列化"))
                .expect("可反序列化");
        assert_eq!(round_trip, result);
    }
}
