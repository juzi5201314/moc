//! `resource/*`：会话虚拟空间的输入补全、结构化列举与读取。
//!
//! `resource/complete` 服务输入框补全；`resource/inspect` 校验输入框里已成形的引用；`resource/list` / `resource/read`
//! 服务 WebUI 文件管理器的虚拟空间分页，URI 命名空间与 core 的
//! `ResourceRouter` 一致（`local://` / `artifact://` / `history://` / `skill://` / `tool://`）。

use serde::{Deserialize, Serialize};

use crate::method::{ClientRequest, Method};
use crate::methods::fs::{FsEntryKind, FsFileEncoding};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResourceComplete;

impl Method for ResourceComplete {
    const NAME: &'static str = "resource/complete";
    type Params = ResourceCompleteParams;
    type Result = ResourceCompleteResult;
    crate::method::json_codec!();
}

impl ClientRequest for ResourceComplete {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceCompleteParams {
    /// 已建会话优先使用会话目录；省略时按 `cwd` 补全工作区路径与技能。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// 草稿工作目录；省略时使用 core 启动目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub prefix: String,
    /// `@` 可按 `file` 或 `dir` 筛选；`//` 指定 `session` 时仅返回有内容的会话资源入口。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceCandidate {
    pub uri: String,
    pub label: String,
    pub description: String,
    pub kind: String,
    pub append_space: bool,
    /// `label` 中被查询命中的字符下标（按 Unicode 标量计、升序），供前端高亮；无查询时为空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceCompleteResult {
    pub candidates: Vec<ResourceCandidate>,
}

/// `resource/inspect`：批量校验输入框里的引用 token（`@path` 与资源 URI），
/// 有效的回展示信息，供前端把它们渲染成整体的引用控件。只读元数据，不读内容。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResourceInspect;

impl Method for ResourceInspect {
    const NAME: &'static str = "resource/inspect";
    type Params = ResourceInspectParams;
    type Result = ResourceInspectResult;
    crate::method::json_codec!();
}

impl ClientRequest for ResourceInspect {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceInspectParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// 草稿工作目录；省略时使用 core 启动目录。无会话时只校验 `@路径` 与技能引用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// 原样的引用 token，如 `@src/main.rs`、`skill://review`。
    pub refs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceInspectResult {
    /// 与 `refs` 逐项对齐；无效引用为 `None`。
    pub refs: Vec<Option<ResourceRefInfo>>,
}

/// 一个有效引用的展示信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceRefInfo {
    /// `file` / `dir` / `skill` / `local` / `history` / `artifact` / `tool`。
    pub kind: String,
    /// 控件上显示的短名（文件名、skill 名等）。
    pub label: String,
    /// 悬停详情：绝对路径或说明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `resource/list`：结构化列举会话虚拟空间的一层。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResourceList;

impl Method for ResourceList {
    const NAME: &'static str = "resource/list";
    type Params = ResourceListParams;
    type Result = ResourceListResult;
    crate::method::json_codec!();
}

impl ClientRequest for ResourceList {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceListParams {
    pub session_id: String,
    /// 要列举的 URI；`""` 是根（列出各命名空间入口）。
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceListEntry {
    /// 子项 URI：`kind == "dir"` 可继续 `resource/list`，`"file"` 可 `resource/read`。
    pub uri: String,
    /// 展示名（文件名或命名空间名）。
    pub name: String,
    /// 从内容头部提取的自然语言标题（计划、交互组件与用户交付工件）；无法提取时省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub kind: FsEntryKind,
    /// 字节数；仅文件有值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// 修改时间（epoch 毫秒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<u64>,
    /// 补充说明（如 skill 的 description）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceListResult {
    /// 回显请求的 URI。
    pub uri: String,
    pub entries: Vec<ResourceListEntry>,
    pub truncated: bool,
}

/// `resource/list_batch`：在同一会话上下文内批量列举多个虚拟空间 URI。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResourceListBatch;

impl Method for ResourceListBatch {
    const NAME: &'static str = "resource/list_batch";
    type Params = ResourceListBatchParams;
    type Result = ResourceListBatchResult;
    crate::method::json_codec!();
}

impl ClientRequest for ResourceListBatch {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceListBatchParams {
    pub session_id: String,
    /// 要列举的 URI 列表，上限 [`crate::methods::fs::FS_BATCH_MAX_ITEMS`]。
    pub uris: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceListBatchItem {
    /// 回显请求的 URI。
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ResourceListResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceListBatchResult {
    /// 与请求 `uris` 顺序逐项对齐。
    pub items: Vec<ResourceListBatchItem>,
}

/// `resource/read`：按 URI 读取资源内容；命名空间不可读，用 `resource/list`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResourceRead;

impl Method for ResourceRead {
    const NAME: &'static str = "resource/read";
    type Params = ResourceReadParams;
    type Result = ResourceReadResult;
    crate::method::json_codec!();
}

impl ClientRequest for ResourceRead {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceReadParams {
    pub session_id: String,
    pub uri: String,
    /// 最多读取的字节数；缺省与上限同 `fs/read_file`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceReadResult {
    /// 回显请求的 URI。
    pub uri: String,
    /// 资源实际字节数（不受 `max_bytes` 截断影响）。
    pub size: u64,
    /// 修改时间（epoch 毫秒）；取不到时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<u64>,
    /// 内容编码判定。
    pub encoding: FsFileEncoding,
    /// UTF-8 正文；`encoding == "binary"` 时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// 资源超过 `max_bytes`，只回了头部（在字符边界截断）。
    pub truncated: bool,
}

/// `resource/write`：向会话可写私有资源写入 UTF-8 内容（如 `artifact://sketches/<name>.json`）；
/// `create_only = true` 时若目标已存在则拒绝覆写，保证历史版本快照不可篡改。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResourceWrite;

impl Method for ResourceWrite {
    const NAME: &'static str = "resource/write";
    type Params = ResourceWriteParams;
    type Result = ResourceWriteResult;
    crate::method::json_codec!();
}

impl ClientRequest for ResourceWrite {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceWriteParams {
    pub session_id: String,
    pub uri: String,
    pub content: String,
    /// 为 `true` 时原子新建文件，目标已存在时报错而不覆盖旧版本。
    #[serde(default)]
    pub create_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResourceWriteResult {
    /// 回显规范化后的目标 URI。
    pub uri: String,
    /// 写入后的实际字节数。
    pub size: u64,
    /// 写入后的修改时间（epoch 毫秒）；取不到时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_ms: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::method::Method;

    #[test]
    fn method_name_and_wire_shape_are_stable() {
        assert_eq!(<ResourceComplete as Method>::NAME, "resource/complete");
        assert_eq!(<ResourceInspect as Method>::NAME, "resource/inspect");
        let params = serde_json::to_value(ResourceCompleteParams {
            session_id: Some("ses_1".into()),
            cwd: None,
            prefix: "local:/".into(),
            kind: None,
        })
        .expect("参数可序列化");
        assert_eq!(
            params,
            serde_json::json!({"session_id":"ses_1","prefix":"local:/"})
        );
        assert!(
            serde_json::from_value::<ResourceCompleteParams>(
                serde_json::json!({"session_id":"ses_1","prefix":"local:/","extra":true})
            )
            .is_err()
        );
    }

    #[test]
    fn list_wire_shape_is_stable() {
        assert_eq!(<ResourceList as Method>::NAME, "resource/list");
        assert_eq!(
            serde_json::to_value(ResourceListParams {
                session_id: "ses_1".into(),
                uri: String::new(),
            })
            .expect("参数可序列化"),
            serde_json::json!({"session_id": "ses_1", "uri": ""})
        );
        let result = serde_json::to_value(ResourceListResult {
            uri: "skill://demo".into(),
            entries: vec![ResourceListEntry {
                uri: "skill://demo/SKILL.md".into(),
                name: "SKILL.md".into(),
                title: None,
                kind: FsEntryKind::File,
                size: Some(4),
                modified_ms: None,
                description: None,
            }],
            truncated: false,
        })
        .expect("结果可序列化");
        assert_eq!(
            result,
            serde_json::json!({
                "uri": "skill://demo",
                "entries": [{"uri": "skill://demo/SKILL.md", "name": "SKILL.md", "kind": "file", "size": 4}],
                "truncated": false
            })
        );
    }

    #[test]
    fn read_wire_shape_is_stable() {
        assert_eq!(<ResourceRead as Method>::NAME, "resource/read");
        assert_eq!(
            serde_json::to_value(ResourceReadParams {
                session_id: "ses_1".into(),
                uri: "local://p.md".into(),
                max_bytes: None,
            })
            .expect("参数可序列化"),
            serde_json::json!({"session_id": "ses_1", "uri": "local://p.md"})
        );
        assert!(
            serde_json::from_value::<ResourceReadParams>(
                serde_json::json!({"session_id": "ses_1"})
            )
            .is_err(),
            "缺少 uri 必须拒绝"
        );
        assert_eq!(
            serde_json::to_value(ResourceReadResult {
                uri: "local://p.md".into(),
                size: 7,
                modified_ms: Some(1),
                encoding: FsFileEncoding::Utf8,
                content: Some("# plan".into()),
                truncated: false,
            })
            .expect("结果可序列化"),
            serde_json::json!({
                "uri": "local://p.md",
                "size": 7,
                "modified_ms": 1,
                "encoding": "utf8",
                "content": "# plan",
                "truncated": false
            })
        );
    }

    #[test]
    fn write_wire_shape_is_stable() {
        assert_eq!(<ResourceWrite as Method>::NAME, "resource/write");
        assert_eq!(
            serde_json::to_value(ResourceWriteParams {
                session_id: "ses_1".into(),
                uri: "artifact://sketches/arch-v2.json".into(),
                content: "{}".into(),
                create_only: true,
            })
            .expect("参数可序列化"),
            serde_json::json!({
                "session_id": "ses_1",
                "uri": "artifact://sketches/arch-v2.json",
                "content": "{}",
                "create_only": true
            })
        );
        let parsed: ResourceWriteParams = serde_json::from_value(serde_json::json!({
            "session_id": "ses_1",
            "uri": "artifact://sketches/arch-v1.json",
            "content": "{}"
        }))
        .expect("create_only 缺省为 false");
        assert!(!parsed.create_only);
        assert_eq!(
            serde_json::to_value(ResourceWriteResult {
                uri: "artifact://sketches/arch-v2.json".into(),
                size: 2,
                modified_ms: Some(10),
            })
            .expect("结果可序列化"),
            serde_json::json!({
                "uri": "artifact://sketches/arch-v2.json",
                "size": 2,
                "modified_ms": 10
            })
        );
    }
}
