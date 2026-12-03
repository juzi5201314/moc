//! `session/request_permission` 反向请求：core 向前端要一次授权。
//!
//! 方向是 服务端→客户端：只有 core 能发起，前端必须用
//! [`crate::ClientBuilder::on_request`] 注册处理器。
//!
//! 契约：
//!
//! - `options` 与 `title` / `body` 由 core 生成，前端只负责展示与回选。
//! - 前端返回的 `option_id` 必须命中 `options`，否则 core 按拒绝处理。
//! - 前端未注册处理器时协议层回 [`crate::RpcErrorCode::MethodNotFound`]，
//!   core 同样按拒绝处理，并把 `permission_resolved.option_id` 记为 `None`。
//! - `title` / `body` 里的文本是给用户看的，core 负责把工具名、命令、路径
//!   等细节拼进去（协议层不做任何本地化）。

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::diff::ToolDiff;
use crate::method::{Method, ServerRequest};

/// `session/request_permission` 的方法标记。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionRequestPermission;

impl Method for SessionRequestPermission {
    const NAME: &'static str = "session/request_permission";
    type Params = PermissionRequestParams;
    type Result = PermissionResult;
    crate::method::json_codec!();
}

impl ServerRequest for SessionRequestPermission {}

/// `session/request_permission` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionRequestParams {
    /// 会话 ID。
    pub session_id: String,
    /// prompt ID。
    pub prompt_id: String,
    /// 本次询问的 ID；与 [`super::update::SessionUpdate::PermissionRequested`] 一致。
    pub request_id: String,
    /// 需要授权的调用 ID。
    pub tool_call_id: String,
    /// 工具名。
    pub tool_name: String,
    /// 一行标题，如「执行命令：cargo test」。
    pub title: String,
    /// 详细内容（命令全文等）；`None` 表示无可展示的细节。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// 结构化展示详情；存在时富交互前端按自然语言、代码、路径与元信息分层渲染，
    /// 缺失时回退到 `title` / `body`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<PermissionDetails>,
    /// `edit` / `write` 的结构化 diff 预览（工具尚未执行，展示的是拟议变更）；
    /// `None` 表示无 diff 可展示。
    ///
    /// 该字段在 v1.1 加入。字段在旧前端的 `deny_unknown_fields` 下无法解析，
    /// 反向请求会失败并被 core 按拒绝处理——core 与前端同仓库同步升级。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<ToolDiff>,
    /// 是否由危险命令护栏触发；前端可据此弱化允许引导，CLI `--allow-tools` 不自动放行。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dangerous: bool,
    /// 可选答案；前端必须回其中一个 `id`。
    pub options: Vec<PermissionOption>,
}

/// 权限请求的结构化展示详情，使 Web 等富交互前端无需解析 `body` 纯文本。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionDetails {
    /// 精炼主标题（不含括号分类与命令片段，由 `category` 与 `command` 独立呈现）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
    /// 简短风险/权限分类胶囊（如「删除动态/未知路径」或目标权限模式）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// 面向人类的自然语言说明（风险原因或申请理由）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// 待执行命令全文；存在时前端以独立等宽代码卡呈现。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// 命中的危险子句片段，用于在 `command` 内局部高亮。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight: Option<String>,
    /// 涉及的越界文件路径列表。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// 规则来源或策略标识（如 `safety_guard:posix_rm`），按低优先级元信息展示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// 补充附注（如生效后的权限约束说明）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 一个可选答案。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionOption {
    /// 选项 ID，由 core 定义（如 `allow_once`）。
    pub id: String,
    /// 展示文案。
    pub label: String,
    /// 选项语义分类，前端可据此决定默认高亮与颜色。
    pub kind: PermissionOptionKind,
}

/// 选项语义分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PermissionOptionKind {
    /// 允许这一次。
    AllowOnce,
    /// 本会话内始终允许同一操作。
    AllowSession,
    /// 拒绝这一次。
    RejectOnce,
}

/// `session/request_permission` 的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionResult {
    /// 前端选中的 `PermissionOption::id`。
    pub option_id: String,
}

/// 便利构造：一个 `allow_once` / `reject_once` 的最小选项集。
pub fn default_options() -> Vec<PermissionOption> {
    vec![
        PermissionOption {
            id: "allow_once".to_owned(),
            label: moc_i18n::t!("protocol.perm.allow_once").into_owned(),
            kind: PermissionOptionKind::AllowOnce,
        },
        PermissionOption {
            id: "reject_once".to_owned(),
            label: moc_i18n::t!("protocol.perm.deny").into_owned(),
            kind: PermissionOptionKind::RejectOnce,
        },
    ]
}

/// 文件路径越界时的选项：允许一次 / 本会话始终允许该路径 / 拒绝。
pub fn path_options() -> Vec<PermissionOption> {
    vec![
        PermissionOption {
            id: "allow_once".to_owned(),
            label: moc_i18n::t!("protocol.perm.allow_once").into_owned(),
            kind: PermissionOptionKind::AllowOnce,
        },
        PermissionOption {
            id: "allow_session".to_owned(),
            label: moc_i18n::t!("protocol.perm.allow_path").into_owned(),
            kind: PermissionOptionKind::AllowSession,
        },
        PermissionOption {
            id: "reject_once".to_owned(),
            label: moc_i18n::t!("protocol.perm.deny").into_owned(),
            kind: PermissionOptionKind::RejectOnce,
        },
    ]
}

/// bash 升级时的选项；`prefix` 只在命令足够简单时给出，展示将写入的规则。
pub fn command_options(prefix: Option<&str>) -> Vec<PermissionOption> {
    let mut options = vec![
        PermissionOption {
            id: "allow_once".to_owned(),
            label: moc_i18n::t!("protocol.perm.allow_once").into_owned(),
            kind: PermissionOptionKind::AllowOnce,
        },
        PermissionOption {
            id: "allow_session".to_owned(),
            label: moc_i18n::t!("protocol.perm.allow_command").into_owned(),
            kind: PermissionOptionKind::AllowSession,
        },
    ];
    if let Some(prefix) = prefix {
        options.push(PermissionOption {
            id: "allow_session_prefix".to_owned(),
            label: moc_i18n::t!("protocol.perm.allow_prefix", prefix = prefix).into_owned(),
            kind: PermissionOptionKind::AllowSession,
        });
    }
    options.push(PermissionOption {
        id: "reject_once".to_owned(),
        label: moc_i18n::t!("protocol.perm.deny").into_owned(),
        kind: PermissionOptionKind::RejectOnce,
    });
    options
}

/// 危险命令确认选项：「拒绝」置于首位，防止 TUI/CLI 默认焦点手滑回车放行；
/// 对盘根/系统根等极高危操作关闭 `allow_session`，只留「拒绝 / 允许一次」。
pub fn dangerous_options(allow_session: bool) -> Vec<PermissionOption> {
    let mut options = vec![
        PermissionOption {
            id: "reject_once".to_owned(),
            label: moc_i18n::t!("protocol.perm.deny").into_owned(),
            kind: PermissionOptionKind::RejectOnce,
        },
        PermissionOption {
            id: "allow_once".to_owned(),
            label: moc_i18n::t!("protocol.perm.allow_once").into_owned(),
            kind: PermissionOptionKind::AllowOnce,
        },
    ];
    if allow_session {
        options.push(PermissionOption {
            id: "allow_session".to_owned(),
            label: moc_i18n::t!("protocol.perm.allow_command").into_owned(),
            kind: PermissionOptionKind::AllowSession,
        });
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_shape() {
        let params = PermissionRequestParams {
            session_id: "ses_7f3a".into(),
            prompt_id: "prompt_1".into(),
            request_id: "perm_1".into(),
            tool_call_id: "call_9".into(),
            tool_name: "bash".into(),
            title: "执行命令：cargo test".into(),
            body: None,
            details: None,
            diff: None,
            dangerous: false,
            options: default_options(),
        };
        assert_eq!(
            serde_json::to_value(&params).expect("可序列化"),
            json!({
                "session_id": "ses_7f3a",
                "prompt_id": "prompt_1",
                "request_id": "perm_1",
                "tool_call_id": "call_9",
                "tool_name": "bash",
                "title": "执行命令：cargo test",
                "options": [
                    { "id": "allow_once", "label": "Allow once", "kind": "allow_once" },
                    { "id": "reject_once", "label": "Deny", "kind": "reject_once" }
                ]
            })
        );
        let round_trip: PermissionRequestParams =
            serde_json::from_value(serde_json::to_value(&params).expect("可序列化"))
                .expect("可反序列化");
        assert_eq!(round_trip, params);
        assert_eq!(
            serde_json::to_value(PermissionResult {
                option_id: "allow_once".into()
            })
            .expect("可序列化"),
            json!({ "option_id": "allow_once" })
        );
        assert!(
            serde_json::from_value::<PermissionRequestParams>(json!({ "session_id": "s" }))
                .is_err()
        );

        let with_details = PermissionRequestParams {
            details: Some(PermissionDetails {
                heading: Some("确认危险命令".into()),
                category: Some("删除动态/未知路径".into()),
                summary: Some("检测到目标无法静态确定的删除操作".into()),
                command: Some("rm -rf \"$tmpdir\"".into()),
                highlight: Some("rm -rf \"$tmpdir\"".into()),
                paths: Vec::new(),
                source: Some("safety_guard:posix_rm".into()),
                note: None,
            }),
            ..params
        };
        let encoded = serde_json::to_value(&with_details).expect("含 details 可序列化");
        assert!(encoded["details"].get("paths").is_none());
        assert!(encoded["details"].get("note").is_none());
        let decoded: PermissionRequestParams =
            serde_json::from_value(encoded).expect("含 details 可反序列化");
        assert_eq!(decoded, with_details);
    }

    #[test]
    fn path_and_command_options_expose_session_grants() {
        let path = path_options();
        assert!(path.iter().any(|option| option.id == "allow_session"
            && option.kind == PermissionOptionKind::AllowSession));
        assert!(
            !path
                .iter()
                .any(|option| option.id == "allow_session_prefix")
        );

        let command = command_options(Some("cargo"));
        assert!(command.iter().any(|option| option.id == "allow_session"));
        let prefix = command
            .iter()
            .find(|option| option.id == "allow_session_prefix")
            .expect("简单命令提供前缀授权");
        assert_eq!(prefix.label, "Allow cargo * for session");
        assert_eq!(prefix.kind, PermissionOptionKind::AllowSession);

        let exact = command_options(None);
        assert!(
            !exact
                .iter()
                .any(|option| option.id == "allow_session_prefix")
        );
        assert_eq!(
            serde_json::to_value(PermissionOptionKind::AllowSession).unwrap(),
            "allow_session"
        );

        let strict = dangerous_options(false);
        assert_eq!(strict.first().map(|o| o.id.as_str()), Some("reject_once"));
        assert!(!strict.iter().any(|o| o.id == "allow_session"));

        let sessionable = dangerous_options(true);
        assert_eq!(
            sessionable.first().map(|o| o.id.as_str()),
            Some("reject_once")
        );
        assert!(sessionable.iter().any(|o| o.id == "allow_session"));
    }
}
