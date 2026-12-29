//! 会话待发队列。读操作不获取写租约，写操作的幂等键不依赖连接或 RPC 序号。

use serde::{Deserialize, Serialize};

use super::{BashCommand, InputPart, PromptMode};
use crate::method::{ClientRequest, Method};

#[derive(Debug, Clone, Copy)]
pub struct SessionQueue;

impl Method for SessionQueue {
    const NAME: &'static str = "session/queue";
    type Params = SessionQueueParams;
    type Result = SessionQueueResult;
    crate::method::json_codec!();
}
impl ClientRequest for SessionQueue {}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionQueueParams {
    pub session_id: String,
    pub command: QueueCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum QueueCommand {
    List,
    Get {
        item_id: String,
    },
    Receipt {
        request_id: String,
    },
    Write {
        request_id: String,
        expected_version: u64,
        action: QueueAction,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum QueueAction {
    Enqueue {
        target_operation_id: String,
        prompt: QueuePrompt,
    },
    /// 仅供内嵌 Core 的 TUI 使用。磁盘中只有顺序占位，不写命令正文。
    Shell {
        target_operation_id: String,
        command: BashCommand,
    },
    Remove {
        item_id: String,
    },
    /// 未给出 before 时移到队尾。
    Move {
        item_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<String>,
    },
    SendNow {
        item_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_operation_id: Option<String>,
    },
    Interrupt {
        target_operation_id: String,
        prompt: QueuePrompt,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct QueuePrompt {
    pub input: Vec<InputPart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<PromptMode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum QueueChange {
    Enqueue,
    Shell,
    Remove,
    Move,
    SendNow,
    Interrupt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct QueueReceipt {
    pub request_id: String,
    pub change: QueueChange,
    pub item_id: String,
    pub version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum QueuePause {
    Interrupted,
    Failed,
    Unverified,
    Review,
    Impossible,
    MissingShell,
    InvalidInput,
    Storage,
}

/// 可广播的轻量投影，不包含正文、附件或请求回执。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct QueueSnapshot {
    pub version: u64,
    pub items: Vec<QueueItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<QueuePause>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitting: Option<String>,
    /// 已领取提示的预留用户条目，允许前端只按 ID 识别提交事件。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submitting_entry_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct QueueItem {
    pub item_id: String,
    pub shell: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<PromptMode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SessionQueueResult {
    pub queue: QueueSnapshot,
    /// 仅列举时返回，与 items 一一对应。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previews: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<QueuePrompt>,
    /// 未命中不代表请求未曾到达。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<QueueReceipt>,
}
