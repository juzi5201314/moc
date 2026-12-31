//! 技能目录查询与摘要维护：独立请求，不创建会话或追加聊天历史。

use crate::method::{ClientRequest, Method, ServerNotification};
use serde::{Deserialize, Serialize};

/// 读取已有会话或草稿工作区的技能目录，不创建会话。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SkillsListParams {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
}

/// 当前目录采用的触发摘要。按单条目录描述估算，未计入全局预算裁剪。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkillCompression {
    pub summary: String,
    pub tokens_before: u64,
    pub tokens_after: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    /// 只返回与当前触发信息匹配的摘要；description 始终为源文件描述。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<SkillCompression>,
    pub source: String,
    /// SKILL.md 的真实路径，草稿也可通过文件面板查看。
    pub path: String,
    pub model_invocable: bool,
    /// 正文已加载；目录可用不等于正文已进入上下文。
    pub loaded: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkillsListResult {
    pub skills: Vec<SkillInfo>,
}

#[derive(Debug, Clone, Copy)]
pub struct SkillsList;
impl Method for SkillsList {
    const NAME: &'static str = "skills/list";
    type Params = SkillsListParams;
    type Result = SkillsListResult;
    crate::method::json_codec!();
}
impl ClientRequest for SkillsList {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SkillsCompactAction {
    #[default]
    Missing,
    Force,
    Cleanup,
    Clear,
}

impl SkillsCompactAction {
    pub fn parse_args(args: &str) -> Result<Self, std::borrow::Cow<'static, str>> {
        let mut words = args.split_whitespace();
        match (words.next(), words.next(), words.next()) {
            (None, None, None) | (Some("compact"), None, None) => Ok(Self::Missing),
            (Some("force"), None, None) => Ok(Self::Force),
            (Some("cleanup"), None, None) => Ok(Self::Cleanup),
            (Some("cleanup"), Some("all"), None) => Ok(Self::Clear),
            _ => Err(moc_i18n::t!("protocol.skills.usage")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SkillsCompactParams {
    /// 已有会话使用其模型与目录；留空时只使用草稿参数，不创建会话。
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub action: SkillsCompactAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkillsCompactResult {
    pub compressed: usize,
    pub skipped: usize,
    pub removed: usize,
    pub tokens_before: u64,
    pub tokens_after: u64,
    /// 只用于临时命令结果，不追加到 transcript。
    pub message: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct SkillsCompact;
impl Method for SkillsCompact {
    const NAME: &'static str = "skills/compact";
    type Params = SkillsCompactParams;
    type Result = SkillsCompactResult;
    crate::method::json_codec!();
}
impl ClientRequest for SkillsCompact {}

#[derive(Debug, Clone, Copy)]
pub struct SkillsCancel;
impl Method for SkillsCancel {
    const NAME: &'static str = "skills/cancel";
    type Params = super::EmptyParams;
    type Result = super::SessionCancelResult;
    crate::method::json_codec!();
}
impl ClientRequest for SkillsCancel {}

/// 全局技能摘要压缩进度与终态广播载荷（复用 [`super::lifecycle::SkillsCompactSnapshot`]）。
pub type SkillsProgressParams = super::lifecycle::SkillsCompactSnapshot;

#[derive(Debug, Clone, Copy)]
pub struct SkillsProgress;
impl Method for SkillsProgress {
    const NAME: &'static str = "skills/progress";
    type Params = SkillsProgressParams;
    type Result = super::Empty;
    crate::method::json_codec!();
}
impl ServerNotification for SkillsProgress {}

/// skill 目录索引变化通知；客户端据此刷新列表与补全数据。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SkillsChanged {}

#[derive(Debug, Clone, Copy)]
pub struct SkillsChangedMethod;
impl Method for SkillsChangedMethod {
    const NAME: &'static str = "skills/changed";
    type Params = SkillsChanged;
    type Result = super::Empty;
    crate::method::json_codec!();
}
impl ServerNotification for SkillsChangedMethod {}

#[cfg(test)]
mod tests {
    use super::SkillsCompactAction;

    #[test]
    fn compact_subcommand_matches_default_and_rejects_extra_arguments() {
        for args in ["", "compact", " compact \n"] {
            assert_eq!(
                SkillsCompactAction::parse_args(args),
                Ok(SkillsCompactAction::Missing)
            );
        }
        for args in ["compact force", "compact all", "cleanup all extra"] {
            assert!(SkillsCompactAction::parse_args(args).is_err());
        }
    }
}
