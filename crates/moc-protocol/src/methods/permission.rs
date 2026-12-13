//! 工具权限确认 DTO（经 `session/update` 广播与 `session/interaction_reply` 结算）。
//!
//! 契约：
//!
//! - `options` 与 `title` / `body` 由 core 生成，前端只负责展示与回选。
//! - 前端返回的 `option_id` 必须命中 `options`，否则 core 按拒绝处理。
//! - `title` / `body` 里的文本是给用户看的，core 负责把工具名、命令、路径
//!   等细节拼进去（协议层不做任何本地化）。

use serde::{Deserialize, Serialize};

use super::diff::ToolDiff;

/// `session/request_permission` 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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

/// 范围高亮的宿主文本位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PermissionSpanTarget {
    /// 落在 `PermissionDetails::command` 内。
    Command,
    /// 落在 `PermissionDetails::paths[0]` 内。
    Path,
}

/// 基于 Unicode 标量值（`char`）计数的左闭右开文本区间。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PermissionTextSpan {
    /// 起始字符下标（含）。
    pub start: usize,
    /// 结束字符下标（不含）。
    pub end: usize,
}

/// 会话级授权的一个细粒度范围档位；由 core 按语义预计算，前端直接展示并回传 `id`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PermissionScope {
    /// 选中该范围时作为 `PermissionResult::option_id` 回传的 ID。
    pub id: String,
    /// 按钮与范围列表展示的明确文案（写明真实生效规则）。
    pub label: String,
    /// 简短规则摘要（如 `/tmp/*`、`git push *`），供菜单与提示展示完整规则。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// 高亮与可点击触发区所在的宿主文本；缺失时仅在菜单/方向键中可选。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<PermissionSpanTarget>,
    /// 预览或锁定本档位时应在宿主文本中高亮的区间。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight: Option<PermissionTextSpan>,
    /// 宿主文本中可悬停预览、点击锁定本档位的片段区间。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<PermissionTextSpan>,
    /// 持久化保存目标；`None` 表示仅当前会话有效，`Some(scope)` 表示同步写入配置文件。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persist: Option<super::management::ConfigScope>,
    /// 关联的会话范围 ID；便于富交互前端将“永久允许”快捷项绑定到当前锁定档位。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_scope_id: Option<String>,
    /// 持久化写入配置的具体规则原文（如 `/tmp`、`git push`），供前端清晰展示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persist_rule: Option<String>,
}

/// 一个可选答案。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PermissionOption {
    /// 选项 ID，由 core 定义（如 `allow_once`）。
    pub id: String,
    /// 展示文案。
    pub label: String,
    /// 选项语义分类，前端可据此决定默认高亮与颜色。
    pub kind: PermissionOptionKind,
    /// 本选项支持交互调节的范围阶梯（按从窄到宽排列，首项为默认）；
    /// 非富交互前端可忽略，直接按 `id` / `label` 回传最窄安全档。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<PermissionScope>,
}

impl PermissionOption {
    /// 构造不带多档范围的普通选项。
    pub fn simple(
        id: impl Into<String>,
        label: impl Into<String>,
        kind: PermissionOptionKind,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind,
            scopes: Vec::new(),
        }
    }

    /// 构造带细粒度范围阶梯的选项；`scopes` 首项作为默认 `id` 与 `label`。
    pub fn scoped(kind: PermissionOptionKind, scopes: Vec<PermissionScope>) -> Option<Self> {
        let first = scopes.first()?;
        Some(Self {
            id: first.id.clone(),
            label: first.label.clone(),
            kind,
            scopes,
        })
    }

    /// 校验前端回传的 `option_id` 是否命中本选项自身或其任意范围档位。
    pub fn matches_id(&self, id: &str) -> bool {
        self.id == id || self.scopes.iter().any(|scope| scope.id == id)
    }
}

/// 选项语义分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PermissionResult {
    /// 前端选中的 `PermissionOption::id` 或其 `scopes` 内某项的 `id`。
    pub option_id: String,
}

/// 便利构造：一个 `allow_once` / `reject_once` 的最小选项集。
pub fn default_options() -> Vec<PermissionOption> {
    vec![
        PermissionOption::simple(
            "allow_once",
            moc_i18n::t!("protocol.perm.allow_once"),
            PermissionOptionKind::AllowOnce,
        ),
        PermissionOption::simple(
            "reject_once",
            moc_i18n::t!("protocol.perm.deny"),
            PermissionOptionKind::RejectOnce,
        ),
    ]
}

/// 文件路径越界时的选项：允许一次 / 本会话允许路径（可按目录逐级放宽）/ 拒绝。
pub fn path_options() -> Vec<PermissionOption> {
    path_options_with_scopes(Vec::new())
}

/// 文件路径越界时的选项（携带由 core 预计算的目录层级范围）。
pub fn path_options_with_scopes(scopes: Vec<PermissionScope>) -> Vec<PermissionOption> {
    let session = PermissionOption::scoped(PermissionOptionKind::AllowSession, scopes)
        .unwrap_or_else(|| {
            PermissionOption::simple(
                "allow_session",
                moc_i18n::t!("protocol.perm.allow_path"),
                PermissionOptionKind::AllowSession,
            )
        });
    vec![
        PermissionOption::simple(
            "allow_once",
            moc_i18n::t!("protocol.perm.allow_once"),
            PermissionOptionKind::AllowOnce,
        ),
        session,
        PermissionOption::simple(
            "reject_once",
            moc_i18n::t!("protocol.perm.deny"),
            PermissionOptionKind::RejectOnce,
        ),
    ]
}

/// bash 升级时的选项；`prefix` 只在命令足够简单时给出，展示将写入的规则。
pub fn command_options(prefix: Option<&str>) -> Vec<PermissionOption> {
    let mut scopes = vec![PermissionScope {
        id: "allow_session".to_owned(),
        label: moc_i18n::t!("protocol.perm.allow_command").into_owned(),
        summary: None,
        target: None,
        highlight: None,
        trigger: None,
        persist: None,
        for_scope_id: None,
        persist_rule: None,
    }];
    if let Some(prefix) = prefix {
        scopes.push(PermissionScope {
            id: "allow_session_prefix".to_owned(),
            label: moc_i18n::t!("protocol.perm.allow_prefix", prefix = prefix).into_owned(),
            summary: Some(format!("{prefix} *")),
            target: None,
            highlight: None,
            trigger: None,
            persist: None,
            for_scope_id: None,
            persist_rule: None,
        });
    }
    command_options_with_scopes(scopes)
}

/// bash 升级时的选项（携带由 core 预计算的逐级命令范围）。
pub fn command_options_with_scopes(scopes: Vec<PermissionScope>) -> Vec<PermissionOption> {
    let session = PermissionOption::scoped(PermissionOptionKind::AllowSession, scopes)
        .unwrap_or_else(|| {
            PermissionOption::simple(
                "allow_session",
                moc_i18n::t!("protocol.perm.allow_command"),
                PermissionOptionKind::AllowSession,
            )
        });
    vec![
        PermissionOption::simple(
            "allow_once",
            moc_i18n::t!("protocol.perm.allow_once"),
            PermissionOptionKind::AllowOnce,
        ),
        session,
        PermissionOption::simple(
            "reject_once",
            moc_i18n::t!("protocol.perm.deny"),
            PermissionOptionKind::RejectOnce,
        ),
    ]
}

/// 危险命令确认选项：「拒绝」置于首位，防止 TUI/CLI 默认焦点手滑回车放行；
/// 对盘根/系统根等极高危操作关闭 `allow_session`，只留「拒绝 / 允许一次」。
pub fn dangerous_options(allow_session: bool) -> Vec<PermissionOption> {
    let scopes = if allow_session {
        vec![PermissionScope {
            id: "allow_session".to_owned(),
            label: moc_i18n::t!("protocol.perm.allow_command").into_owned(),
            summary: None,
            target: None,
            highlight: None,
            trigger: None,
            persist: None,
            for_scope_id: None,
            persist_rule: None,
        }]
    } else {
        Vec::new()
    };
    dangerous_options_with_scopes(scopes)
}

/// 危险命令确认选项（携带由 core 预计算的细粒度会话豁免范围；空列表表示禁止会话级豁免）。
pub fn dangerous_options_with_scopes(scopes: Vec<PermissionScope>) -> Vec<PermissionOption> {
    let mut options = vec![
        PermissionOption::simple(
            "reject_once",
            moc_i18n::t!("protocol.perm.deny"),
            PermissionOptionKind::RejectOnce,
        ),
        PermissionOption::simple(
            "allow_once",
            moc_i18n::t!("protocol.perm.allow_once"),
            PermissionOptionKind::AllowOnce,
        ),
    ];
    if let Some(session) = PermissionOption::scoped(PermissionOptionKind::AllowSession, scopes) {
        options.push(session);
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
        let session = command
            .iter()
            .find(|option| option.id == "allow_session")
            .expect("命令提供会话授权");
        assert_eq!(session.kind, PermissionOptionKind::AllowSession);
        let prefix = session
            .scopes
            .iter()
            .find(|scope| scope.id == "allow_session_prefix")
            .expect("简单命令在 scopes 内提供前缀授权");
        assert_eq!(prefix.label, "Allow cargo * for session");

        let exact = command_options(None);
        let exact_session = exact
            .iter()
            .find(|option| option.id == "allow_session")
            .expect("复杂命令仍提供精确会话授权");
        assert!(
            !exact_session
                .scopes
                .iter()
                .any(|scope| scope.id == "allow_session_prefix")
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
