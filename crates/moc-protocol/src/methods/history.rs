//! 历史页的大结果传输：冻结一次结果，逐块读取，原 `session/load_page` 契约不变。
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::{
    SessionLoadPageParams, SessionLoadPageResult, ToolDiff, TranscriptChildCall, TranscriptEntry,
};
use crate::{ClientRequest, Method};

#[derive(Debug, Clone, Copy)]
pub struct SessionHistory;

impl Method for SessionHistory {
    const NAME: &'static str = "session/history";
    type Params = SessionHistoryParams;
    type Result = SessionHistoryResult;
    crate::method::json_codec!();
}
impl ClientRequest for SessionHistory {}

/// 块偏移以冻结 JSON 的 UTF-8 字节计；同一偏移可重读，直到 close 或过期。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionHistoryParams {
    Open {
        page: SessionLoadPageParams,
    },
    View {
        session_id: String,
        target: HistoryViewTarget,
    },
    Read {
        transfer_id: String,
        offset: u64,
        /// 本次期望读取的最大字节数；省略时使用服务端默认块大小，过大或过小由服务端钳制。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_bytes: Option<u32>,
    },
    Close {
        transfer_id: String,
    },
}

crate::methods::tagged_de::impl_tagged_deserialize!(
    SessionHistoryParams,
    tag = "action",
    deny_unknown = true,
    variants = [
        "open" => Open { page: req },
        "view" => View { session_id: req, target: req },
        "read" => Read { transfer_id: req, offset: req, max_bytes: opt },
        "close" => Close { transfer_id: req },
    ]
);

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SessionHistoryResult {
    Page {
        page: Box<SessionLoadPageResult>,
    },
    View {
        payload: Box<HistoryView>,
    },
    /// data 按序拼接后反序列化为请求对应的完整页或详情；末块 next_offset 为 None。
    Chunk {
        transfer_id: String,
        offset: u64,
        data: String,
        next_offset: Option<u64>,
    },
    Closed,
}

crate::methods::tagged_de::impl_tagged_deserialize!(
    SessionHistoryResult,
    tag = "type",
    deny_unknown = true,
    variants = [
        "page" => Page { page: req },
        "view" => View { payload: req },
        "chunk" => Chunk { transfer_id: req, offset: req, data: req, next_offset: opt },
        "closed" => Closed,
    ]
);

/// 只读转写定位符。子调用必须在指定父调用的范围内查找。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryViewTarget {
    /// 固定在 before_id 之前，从最早的第 offset 轮开始读取。超出传输预算时用 cursor 向前续读。
    Turns {
        before_id: String,
        offset: u32,
        count: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
    },
    /// 已折叠的工作段，从首条记录到末条回复的最终正文之前，按时间正序分页。
    Work {
        first_id: String,
        last_id: String,
        offset: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end_offset: Option<u32>,
    },
    Children {
        parent_tool_call_id: String,
        offset: u32,
    },
    Child {
        parent_tool_call_id: String,
        id: String,
    },
    Entry {
        id: String,
    },
    /// 只取顶层工具结果条目的补丁，不返回结果正文。
    EntryDiff {
        id: String,
    },
    /// 只取子调用的补丁，不返回参数与结果。
    ChildDiff {
        parent_tool_call_id: String,
        id: String,
    },
}

crate::methods::tagged_de::impl_tagged_deserialize!(
    HistoryViewTarget,
    tag = "kind",
    deny_unknown = true,
    variants = [
        "turns" => Turns { before_id: req, offset: req, count: req, cursor: opt },
        "work" => Work { first_id: req, last_id: req, offset: req, end_offset: opt },
        "children" => Children { parent_tool_call_id: req, offset: req },
        "child" => Child { parent_tool_call_id: req, id: req },
        "entry" => Entry { id: req },
        "entry_diff" => EntryDiff { id: req },
        "child_diff" => ChildDiff { parent_tool_call_id: req, id: req },
    ]
);

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryView {
    Turns {
        entries: Vec<TranscriptEntry>,
        chat: ChatHistoryPreview,
        next_cursor: Option<String>,
    },
    Work {
        entries: Vec<TranscriptEntry>,
        chat: ChatHistoryPreview,
        next_offset: Option<u32>,
    },
    Children {
        items: Vec<HistoryChildPreview>,
        next_offset: Option<u32>,
    },
    Child {
        call: TranscriptChildCall,
    },
    Entry {
        entry: TranscriptEntry,
    },
    Diff {
        diff: Option<ToolDiff>,
    },
}

crate::methods::tagged_de::impl_tagged_deserialize!(
    HistoryView,
    tag = "kind",
    deny_unknown = true,
    variants = [
        "turns" => Turns { entries: req, chat: req, next_cursor: opt },
        "work" => Work { entries: req, chat: req, next_offset: opt },
        "children" => Children { items: req, next_offset: opt },
        "child" => Child { call: req },
        "entry" => Entry { entry: req },
        "diff" => Diff { diff: opt },
    ]
);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct HistoryChildPreview {
    /// 轻量展示用参数、结果和补丁，不应作为全文复制。
    pub preview: TranscriptChildCall,
    pub deferred: bool,
    /// 结果正文被省略时的计数；预览文本不能再用于统计。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stat: Option<HistoryResultStat>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ChatHistoryPreview {
    /// 详情窗口投影时已统计的 JSON 字节数，供浏览器估算缓存体积。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub preview_bytes: u32,
    /// 首屏正文之前的工具改动统计，补丁正文按 target 读取。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier_changes: Vec<HistoryWorkChange>,
    /// 以 partial_user 或页首为边界，此前可随机读取的完整轮数。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub earlier_turns: u32,
    /// `earlier_turns` 内各用户消息轮的轻量导航索引（按时间正序），供侧边 Turn Rail 预览与跨页直达。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier_outline: Vec<HistoryTurnOutline>,
    /// 回复 ID → 回复之前折叠的工作段，展开时才读取明细。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub folded_work: BTreeMap<String, HistoryWork>,
    /// 条目 ID → 保留位置但省略了全文的内容块下标。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub deferred_entries: BTreeMap<String, Vec<u32>>,
    /// 条目 ID → 只预取统计的顶层工具补丁。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub entry_changes: BTreeMap<String, Vec<HistoryFileStat>>,
    /// 工具调用 ID → 被省略结果的计数。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub result_stats: BTreeMap<String, HistoryResultStat>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub child_groups: Vec<HistoryChildGroup>,
}

/// 历史轮次轻量导航条目：仅承载侧边刻度跳转与悬浮预览所需摘要，不含完整正文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct HistoryTurnOutline {
    /// 在 `earlier_turns` 中的 0-based 轮次下标，对应 `HistoryViewTarget::Turns { offset }`。
    pub turn_offset: u32,
    /// 该轮用户消息条目 ID，历史页挂载后用于精确对齐目标气泡。
    pub entry_id: String,
    /// 用户消息毫秒时间戳。
    pub at_ms: u64,
    /// 用户消息纯文本短摘要（剥离注入附件并截断）。
    pub prompt: String,
    /// 该轮最终助手回复纯文本短摘要；无正文回复时省略。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reply: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct HistoryWork {
    pub first_id: String,
    pub last_id: String,
    pub at_ms: u64,
    /// 复制整轮回复时需要一并取回中间正文。
    pub has_text: bool,
    /// 后续各页相对 first_id 的条目偏移，不拆开调用与结果。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub page_starts: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<HistoryWorkChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct HistoryWorkChange {
    pub tool_call_id: String,
    pub name: String,
    pub at_ms: u64,
    pub target: HistoryViewTarget,
    pub files: Vec<HistoryFileStat>,
}

/// 按完整结果统计的计数，口径与 web 工具摘要相同；零值省略。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct HistoryResultStat {
    /// read 实际交付的行数。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub read_lines: u32,
    /// grep 匹配行数。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub grep_matches: u32,
    /// grep 有匹配的文件数。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub grep_files: u32,
    /// find 返回的路径数。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub find_paths: u32,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct HistoryChildGroup {
    pub parent_tool_call_id: String,
    pub count: u32,
    /// Changes 与工作段计数使用统计，不需预取每个子调用的补丁。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<HistoryChildChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct HistoryChildChange {
    pub id: String,
    pub files: Vec<HistoryFileStat>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct HistoryFileStat {
    pub path: String,
    pub added: u32,
    pub removed: u32,
}
