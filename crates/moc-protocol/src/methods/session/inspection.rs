//! 用户侧会话信息与 Markdown 导出；正文与结构化摘要均由 core 生成，不加入模型历史。

use crate::method::{ClientRequest, Method};
use serde::{Deserialize, Serialize};

/// `/debuginfo`：工具使用统计和上下文压缩记录。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionDebugInfo;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionDebugInfoParams {
    pub session_id: String,
}

/// 单个工具或总计的执行结果计数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ToolUsageCounts {
    pub calls: u64,
    pub completed: u64,
    pub error: u64,
    pub denied: u64,
    pub cancelled: u64,
    pub pending: u64,
}

/// 单个工具的调用统计行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ToolUsageRow {
    pub name: String,
    pub counts: ToolUsageCounts,
}

/// `/debuginfo` 响应：包含面向终端的本地化纯文本与面向富前端的结构化统计。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionDebugInfoResult {
    /// 本地化纯文本报告（供 TUI/CLI 输出与纯文本复制）。
    pub text: String,
    /// 按调用次数降序、名称升序排列的工具统计行。
    pub tools: Vec<ToolUsageRow>,
    /// 全部工具的汇总统计。
    pub total: ToolUsageCounts,
    /// 上下文压缩次数。
    pub compactions: u64,
    /// 按发生顺序排列的压缩记录；旧响应没有此字段。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compaction_history: Vec<super::CompactionInfo>,
}

impl Method for SessionDebugInfo {
    const NAME: &'static str = "session/debug_info";
    type Params = SessionDebugInfoParams;
    type Result = SessionDebugInfoResult;
    crate::method::json_codec!();
}
impl ClientRequest for SessionDebugInfo {}

/// `/session`：当前会话身份、文件与分类存储大小。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionInspect;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionInspectParams {
    pub session_id: String,
}

/// 某一类存储空间的统计。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionSpaceStats {
    pub files: u64,
    pub bytes: u64,
    #[serde(default)]
    pub incomplete: bool,
}

/// 会话日志文件的磁盘状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SessionLogState {
    Present,
    NotWritten,
    NotFile,
    Unreadable,
}

/// 会话附属目录分组。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionInspectGroup {
    /// 原始目录名（如 `plans`、`artifacts`、`outputs`、`jobs`）。
    pub key: String,
    /// 本地化展示标签（如 `Plans · local://`）。
    pub label: String,
    /// 磁盘绝对路径。
    pub path: String,
    /// 对应的会话资源命名空间 URI（存在时前端可直接定位到会话文件树）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_uri: Option<String>,
    pub space: SessionSpaceStats,
}

/// `/session` 响应：包含面向终端的本地化纯文本与面向富前端的结构化元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionInspectResult {
    /// 本地化纯文本报告（供 TUI/CLI 输出与纯文本复制）。
    pub text: String,
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from: Option<String>,
    pub transcript_path: String,
    pub transcript_bytes: u64,
    pub transcript_state: SessionLogState,
    pub compressed: bool,
    pub sidecar_dir: String,
    pub groups: Vec<SessionInspectGroup>,
    pub own: SessionSpaceStats,
    pub children: SessionSpaceStats,
    pub cache: SessionSpaceStats,
}

impl Method for SessionInspect {
    const NAME: &'static str = "session/inspect";
    type Params = SessionInspectParams;
    type Result = SessionInspectResult;
    crate::method::json_codec!();
}
impl ClientRequest for SessionInspect {}

/// `/export`：将会话历史脱敏后导出为 Markdown 文件。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionExport;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionExportParams {
    pub session_id: String,
    /// 绝对路径或相对于会话工作区的路径；省略时自动命名，已有文件不覆盖。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SessionExportResult {
    pub path: String,
    /// 正文的 JSON 编码超过 8 MiB 时省略，文件仍完整保存。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

impl Method for SessionExport {
    const NAME: &'static str = "session/export";
    type Params = SessionExportParams;
    type Result = SessionExportResult;
    crate::method::json_codec!();
}
impl ClientRequest for SessionExport {}

#[cfg(test)]
mod tests {
    use super::SessionExportResult;

    #[test]
    fn export_content_is_optional_but_empty_content_is_preserved() {
        let result: SessionExportResult = serde_json::from_str(r#"{"path":"export.md"}"#).unwrap();
        assert!(result.content.is_none());
        assert_eq!(
            serde_json::to_value(&result).unwrap(),
            serde_json::json!({"path":"export.md"})
        );
        let result: SessionExportResult =
            serde_json::from_str(r#"{"path":"export.md","content":""}"#).unwrap();
        assert_eq!(result.content.as_deref(), Some(""));
        assert_eq!(serde_json::to_value(&result).unwrap()["content"], "");
        assert!(
            serde_json::from_str::<SessionExportResult>(r#"{"path":"export.md","content":123}"#)
                .is_err()
        );
    }
}
