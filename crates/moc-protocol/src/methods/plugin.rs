//! 插件系统的方法：列出已加载插件、执行插件斜杠命令。

use crate::commands::{
    CommandExecutionKind, CommandParamMeta, SessionConflictTag, SessionRequirementTag,
};
use crate::method::{ClientRequest, Method};
use serde::{Deserialize, Serialize};

/// `plugin/list`：本工作区已发现并加载的插件及其注册项。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PluginList;
impl Method for PluginList {
    const NAME: &'static str = "plugin/list";
    type Params = PluginListParams;
    type Result = PluginListResult;
    crate::method::json_codec!();
}
impl ClientRequest for PluginList {}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PluginListParams {
    /// 查询哪个工作目录的插件；`None` 表示用会话自己的 cwd。
    #[serde(default)]
    pub session_id: String,
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PluginListResult {
    pub plugins: Vec<PluginInfo>,
}
/// 一个插件的可见状态。`error` 非空表示它加载失败或已在本进程内被禁用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PluginInfo {
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// 发现来源（项目/用户/配置目录）。
    pub source: String,
    pub dir: String,
    #[serde(default)]
    pub tools: Vec<PluginToolInfo>,
    #[serde(default)]
    pub commands: Vec<PluginCommandInfo>,
    #[serde(default)]
    pub error: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PluginToolInfo {
    pub name: String,
    pub description: String,
    /// 该工具可见的执行模式（`default`/`ask`/`plan`）。
    pub modes: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PluginCommandInfo {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub usage: String,
    /// 可选结构化参数声明；与内置命令共用 [`CommandParamMeta`]，省略时前端按 `usage` 降级处理。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<CommandParamMeta>,
    /// 执行语义分类；省略时按 [`CommandExecutionKind::MainOperation`] 处理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<CommandExecutionKind>,
    /// 是否允许在主任务运行中执行；省略时按 `false` 处理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_during_task: Option<bool>,
    /// 会话模式冲突标签；省略时默认包含 [`SessionConflictTag::SwarmMember`]。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<SessionConflictTag>,
    /// 会话正向状态前提标签；任一标签未满足时不可执行。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<SessionRequirementTag>,
}

/// `plugin/reload`：丢弃该工作区的插件宿主并重新发现、加载。
///
/// 插件在本进程内因失败被停用后，这是除重启 moc 之外的唯一恢复路径。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PluginReload;
impl Method for PluginReload {
    const NAME: &'static str = "plugin/reload";
    type Params = PluginReloadParams;
    type Result = PluginReloadResult;
    crate::method::json_codec!();
}
impl ClientRequest for PluginReload {}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PluginReloadParams {
    /// 重载哪个工作目录的插件；`None` 表示用会话自己的 cwd。
    #[serde(default)]
    pub session_id: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PluginReloadResult {
    /// 重载后的完整插件清单（与 `plugin/list` 相同）。
    pub plugins: Vec<PluginInfo>,
}

/// `plugin/run_command`：执行一个插件注册的斜杠命令。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PluginRunCommand;
impl Method for PluginRunCommand {
    const NAME: &'static str = "plugin/run_command";
    type Params = PluginRunCommandParams;
    type Result = PluginRunCommandResult;
    crate::method::json_codec!();
}
impl ClientRequest for PluginRunCommand {}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PluginRunCommandParams {
    pub session_id: String,
    /// 命令名，不含前导斜杠。
    pub name: String,
    #[serde(default)]
    pub args: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PluginRunCommandResult {
    /// 插件返回的文本；前端按普通输出展示。
    pub text: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plugin_tool_info_round_trips_the_current_contract() {
        let expected = json!({
            "name": "demo",
            "description": "演示",
            "modes": ["default", "plan"],
        });
        let tool: PluginToolInfo = serde_json::from_value(expected.clone()).expect("工具声明");
        assert_eq!(serde_json::to_value(tool).expect("序列化"), expected);
    }

    #[test]
    fn plugin_command_info_round_trips_legacy_and_structured_params() {
        let legacy = json!({
            "name": "hello",
            "description": "问候",
            "usage": "[称呼]",
        });
        let decoded: PluginCommandInfo = serde_json::from_value(legacy.clone()).expect("旧形状");
        assert!(decoded.params.is_empty());
        assert_eq!(serde_json::to_value(&decoded).expect("序列化"), legacy);

        let structured = json!({
            "name": "loop",
            "description": "重复执行指令",
            "usage": "",
            "params": [
                {
                    "name": "count",
                    "kind": "number",
                    "required": true,
                    "description": "重复次数",
                    "placeholder": "例如 3",
                },
                {
                    "name": "command",
                    "kind": "text",
                    "required": true,
                    "description": "指令内容",
                },
            ],
        });
        let decoded: PluginCommandInfo =
            serde_json::from_value(structured.clone()).expect("带结构化参数");
        assert_eq!(decoded.params.len(), 2);
        assert_eq!(serde_json::to_value(&decoded).expect("序列化"), structured);
    }
}
