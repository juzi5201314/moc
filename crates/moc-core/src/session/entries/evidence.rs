//! 工具回执的内部证据。结果条目 ID 和调用 ID 取自宿主条目，不另存会随分支失效的索引。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolEvidence {
    Ask(Vec<AskRecord>),
    /// 仅前台进程实际返回的退出码；后台命令以作业终态为准。
    BashExit(i32),
    /// 原始媒体只供主会话按调用 ID 重放，不写入工具展示文本。
    VideoView(std::sync::Arc<moc_llm::media::video::VideoPage>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskSource {
    User,
    Recommended,
    Delegated,
    Skipped,
    Cancelled,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskRecord {
    pub id: String,
    pub question: String,
    pub source: AskSource,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<String>,
    /// 原回答内的 #序号和 #文件名。文件正文和图片只保留在原有结果中。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
}
