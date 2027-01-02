//! webui 前端状态：界面偏好与用户手动添加的工作区目录。
//!
//! 状态保存在 core 的 `config_home()/web.toml`，与 `tui.toml` 同类：是前端
//! 自己的文件，不进入 core 项目配置合并；其中 `widgets` / `sketches` / `visual_boost`
//! 同时决定顶层 webui 会话是否向模型暴露内置 `generative-ui` / `vector-sketch` skill
//! 及可视化倾向增强提示词。多浏览器经
//! `web/state` / `web/state_save` 读写同一份文件，写以 `revision` 乐观锁互斥。
//!
//! 布局、标签页这类设备态仍在浏览器侧，不走这两个方法。
//!
//! `web/state_save` 成功后 core 向其余读过 `web/state` 的连接广播
//! `web/state_updated`，负载就是新文档——收到即采用，无需回读。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::SessionPermission;
use crate::method::{ClientRequest, Method, ServerNotification};

/// `web/state`。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WebStateGet;

impl Method for WebStateGet {
    const NAME: &'static str = "web/state";
    type Params = WebStateGetParams;
    type Result = WebStateDocument;
    crate::method::json_codec!();
}

impl ClientRequest for WebStateGet {}

/// `web/state` 的参数：空对象。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WebStateGetParams {}

/// `web/state_save`：整文档写回。保存其他窗口同时改动的字段，请先重读再提交。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WebStateSave;

impl Method for WebStateSave {
    const NAME: &'static str = "web/state_save";
    type Params = WebStateSaveParams;
    type Result = WebStateDocument;
    crate::method::json_codec!();
}

impl ClientRequest for WebStateSave {}

/// `web/state_save` 的参数。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WebStateSaveParams {
    /// 最近一次 `web/state` 返回的 `revision`；不一致时 core 拒绝写入。
    pub revision: String,
    pub state: WebState,
}

/// 界面基准字号默认值与允许范围（px）。
pub const DEFAULT_WEB_FONT_SIZE: u8 = 14;
pub const MIN_WEB_FONT_SIZE: u8 = 12;
pub const MAX_WEB_FONT_SIZE: u8 = 20;

/// 代码与终端等宽字号默认值与允许范围（px）。
pub const DEFAULT_WEB_CODE_FONT_SIZE: u8 = 13;
pub const MIN_WEB_CODE_FONT_SIZE: u8 = 11;
pub const MAX_WEB_CODE_FONT_SIZE: u8 = 20;

/// 字体名称/偏好字符串的最大字符数，防止手改 `web.toml` 写入过长内容。
pub const MAX_WEB_FONT_FAMILY_LEN: usize = 256;

/// 规整字体偏好字符串：裁剪空白、剔除控制字符与 CSS 结构敏感字符，并将 `system` 归一为空串。
fn normalize_font_family(value: &mut String) {
    let cleaned: String = value
        .chars()
        .filter(|ch| !ch.is_control() && !matches!(ch, ';' | '{' | '}' | '<' | '>'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("system") {
        value.clear();
        return;
    }
    *value = trimmed.chars().take(MAX_WEB_FONT_FAMILY_LEN).collect();
}

/// `web.toml` 的内容：字段名与 `tui.toml` 的对应项保持同一套词汇。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct WebState {
    /// 界面主题；`system` 跟随系统明暗。
    pub theme: WebTheme,
    /// 界面与正文字体偏好：空串跟随系统无衬线；支持 `serif`、`mono`、`uploaded:<id>` 或自定义字体族。
    pub font_family: String,
    /// 代码、编辑器与终端等宽字体偏好：空串跟随系统等宽；支持 `uploaded:<id>` 或自定义字体族。
    pub code_font_family: String,
    /// 界面基准字号（px，12–20），全局各级字号按比例联动。
    pub font_size: u8,
    /// 代码块、文件编辑器与终端的等宽字号（px，11–20）。
    pub code_font_size: u8,
    /// 对话正文与输入框的最大列宽档位。
    pub chat_width: WebChatWidth,
    /// 会话运行中按 Enter：`steering` 并入当前提示，`interrupt` 先停下再提问。
    pub active_submit: WebSubmitAction,
    /// 运行中互换 Enter 与 Ctrl+Enter：`true` 时 Enter 排队，Ctrl+Enter 按 `active_submit` 发送。
    pub queue_on_enter: bool,
    /// ↑/↓ 输入历史的范围。仅同步偏好，历史正文保存在当前浏览器。
    pub history_scope: WebHistoryScope,
    /// 后台中弹出需要处理的授权/提问时，发一条系统通知。
    pub notify: bool,
    /// 新建会话默认使用的命令执行权限；记住用户上次主动选择，初始默认 `full`。
    pub permission: SessionPermission,
    /// 思考块的显示档位：隐藏只留标题行，简略显示末尾预览，完整显示全文。
    pub thinking_detail: WebDetailLevel,
    /// 工具块的显示档位：隐藏只留标题行，简略按工具给少量预览，完整显示全部输出。
    pub tool_detail: WebDetailLevel,
    /// 工作过程的自动折叠范围。`previous` 在发送下一条用户消息时收起当前轮。
    pub work_collapse: WebWorkCollapse,
    /// 允许在主对话中渲染交互式 `widget` 代码块，并向模型暴露内置 `generative-ui` skill。
    pub widgets: bool,
    /// 允许在主对话中渲染可编辑矢量画板 `sketch` 代码块，并向模型暴露内置 `vector-sketch` skill。
    pub sketches: bool,
    /// 全局画板默认视觉风格预设（Agent 出图与手动开画板共用）。
    pub sketch_style: WebSketchStyle,
    /// 开启后向顶层 WebUI 会话的系统提示词追加可视化倾向提醒，按复杂度引导选用 Mermaid、矢量画板或 HTML 组件。
    pub visual_boost: bool,
    /// 输入框状态条上下文占用指示器的样式。
    pub context_indicator: WebContextIndicator,
    /// 会话栏按会话活动自动排列工作区，不覆盖手动顺序。
    pub auto_sort_workspaces: bool,
    /// 侧栏「工作区」里用户手动添加的目录，按添加先后排列。
    pub workspaces: Vec<String>,
}

impl WebState {
    /// 把数值与字体偏好规整到合法范围，避免手改 `web.toml` 写入极端或非法值破坏界面。
    pub fn normalize(&mut self) {
        normalize_font_family(&mut self.font_family);
        normalize_font_family(&mut self.code_font_family);
        self.font_size = self.font_size.clamp(MIN_WEB_FONT_SIZE, MAX_WEB_FONT_SIZE);
        self.code_font_size = self
            .code_font_size
            .clamp(MIN_WEB_CODE_FONT_SIZE, MAX_WEB_CODE_FONT_SIZE);
    }
}

impl Default for WebState {
    fn default() -> Self {
        Self {
            theme: WebTheme::System,
            font_family: String::new(),
            code_font_family: String::new(),
            font_size: DEFAULT_WEB_FONT_SIZE,
            code_font_size: DEFAULT_WEB_CODE_FONT_SIZE,
            chat_width: WebChatWidth::Standard,
            active_submit: WebSubmitAction::Steering,
            queue_on_enter: false,
            history_scope: WebHistoryScope::Workspace,
            notify: false,
            permission: SessionPermission::Full,
            thinking_detail: WebDetailLevel::Brief,
            tool_detail: WebDetailLevel::Brief,
            work_collapse: WebWorkCollapse::default(),
            widgets: true,
            sketches: true,
            sketch_style: WebSketchStyle::HandDrawn,
            visual_boost: true,
            context_indicator: WebContextIndicator::Zones,
            auto_sort_workspaces: false,
            workspaces: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WebChatWidth {
    #[default]
    Standard,
    Wide,
    Full,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WebHistoryScope {
    Off,
    #[default]
    Workspace,
    Global,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WebTheme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WebSubmitAction {
    #[default]
    Steering,
    Interrupt,
}

/// 思考块 / 工具块的显示档位，与 `tui.toml` 的 `thinking_detail`、`tool_detail` 同义。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WebDetailLevel {
    Hidden,
    #[default]
    Brief,
    Full,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WebWorkCollapse {
    Never,
    #[default]
    Previous,
    All,
}

/// 画板全局视觉风格预设：默认手绘草图风，可切换精致几何或工程蓝图风。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WebSketchStyle {
    #[default]
    HandDrawn,
    Clean,
    Blueprint,
}

/// 上下文占用指示器样式：均只占一个圆环位置（`percent` 额外跟随百分比）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WebContextIndicator {
    /// 细弧圆环 + 阈值径向短刻度（旧样式）。
    Classic,
    /// 圆环 + 百分比数字。
    Percent,
    /// 实心扇形，阈值之后的扇区铺淡橙底。
    Pie,
    /// 粗弧圆环，阈值之后的底环染成淡橙。
    #[default]
    Zones,
    /// 圆内液位自下而上填充，阈值为水平虚线。
    Level,
}

/// 一份带版本戳的状态文档。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WebStateDocument {
    /// 文件内容的版本戳；`web/state_save` 必须带上最新读到的值。
    pub revision: String,
    /// `web.toml` 是否已存在；`false` 时前端可以把旧版 localStorage 数据迁上来。
    pub exists: bool,
    pub state: WebState,
}

/// `web/state_updated` 的方法标记：保存成功后 core 扇出给其余连接。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WebStateUpdated;

impl Method for WebStateUpdated {
    const NAME: &'static str = "web/state_updated";
    type Params = WebStateDocument;
    type Result = crate::methods::Empty;
    crate::method::json_codec!();
}

// 通知不返回结果；`Result` 只是 `Method` 的形状要求。
impl ServerNotification for WebStateUpdated {}

// ---------- 侧栏会话工作流元数据（`config_home()/web-session-meta.json`） ----------

/// `web/session_meta`：读取独立的侧栏会话元数据文档，并登记后续变更广播。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WebSessionMetaGet;

impl Method for WebSessionMetaGet {
    const NAME: &'static str = "web/session_meta";
    type Params = WebSessionMetaGetParams;
    type Result = WebSessionMetaDocument;
    crate::method::json_codec!();
}

impl ClientRequest for WebSessionMetaGet {}

/// `web/session_meta` 的参数：空对象。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WebSessionMetaGetParams {}

/// `web/session_meta_patch`：按操作/维度原子合并侧栏会话元数据，避免多标签页整文档覆盖冲突。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WebSessionMetaPatch;

impl Method for WebSessionMetaPatch {
    const NAME: &'static str = "web/session_meta_patch";
    type Params = WebSessionMetaPatchParams;
    type Result = WebSessionMetaDocument;
    crate::method::json_codec!();
}

impl ClientRequest for WebSessionMetaPatch {}

/// 单会话一次性提醒（终态异常/取消、蜂群暂停/中断/草案、待审计划）的已读消隐指纹。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct WebDismissedAlerts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

/// 按维度清理一次性提醒已读指纹的掩码。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct WebDismissedAlertClearMask {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outcome: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub swarm: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plan: bool,
}

/// `config_home()/web-session-meta.json` 持久化的侧栏会话工作流状态（带硬上限与自动裁剪）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct WebSessionMeta {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub order_by_cwd: BTreeMap<String, Vec<String>>,
    /// 明确手动排序的工作区；其余 `order_by_cwd` 仅为旧版快照，不参与默认排序。
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub manual_order_cwds: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todos: Vec<String>,
    /// 各工作区 Todo 分区的手动顺序；独立于常规会话的 `order_by_cwd` / `manual_order_cwds`。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub todo_order_by_cwd: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dismissed_alerts: BTreeMap<String, WebDismissedAlerts>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_order: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_workspaces: Vec<String>,
}

/// `web/session_meta_patch` 的增量合并参数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default, deny_unknown_fields)]
pub struct WebSessionMetaPatchParams {
    /// 迁入旧版会话顺序快照，不覆盖已确认的手动顺序。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set_order_by_cwd: BTreeMap<String, Vec<String>>,
    /// 保存指定工作区的手动会话顺序；空数组表示恢复按最近更新时间排序。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set_manual_order_by_cwd: BTreeMap<String, Vec<String>>,
    /// 保存指定工作区 Todo 分区的手动顺序；空数组或不足两条时清除该工作区的 Todo 手动顺序。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set_todo_order_by_cwd: BTreeMap<String, Vec<String>>,
    /// 追加尚未记录的工作区路径到 `recent_workspaces` 尾部。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_recent_workspaces: Vec<String>,
    /// 若为 `Some`，整体替换 `workspace_order`（空数组表示重置为默认顺序）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_workspace_order: Option<Vec<String>>,
    /// 设置会话未读标记：`true` 标未读，`false` 清除未读。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set_unread: BTreeMap<String, bool>,
    /// 设置会话手动 Todo：`true` 标记，`false` 清除。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set_todos: BTreeMap<String, bool>,
    /// 按维度合并一次性提醒已读指纹（不覆盖同会话其他维度）。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub merge_dismissed_alerts: BTreeMap<String, WebDismissedAlerts>,
    /// 按维度清理一次性提醒已读指纹。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub clear_dismissed_alerts: BTreeMap<String, WebDismissedAlertClearMask>,
    /// 移除指定会话的全部元数据记录。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_sessions: Vec<String>,
    /// 若为 `Some`，按当前存活 `session_id -> cwd` 裁剪失效会话记录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prune_live_cwd_by_id: Option<BTreeMap<String, String>>,
    /// 配合 `prune_live_cwd_by_id` 一并裁剪已失效工作区路径（保留存活会话目录与手动目录）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prune_keep_workspaces: Option<Vec<String>>,
}

/// 一份带版本戳的侧栏会话元数据文档。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct WebSessionMetaDocument {
    /// 文件内容的版本戳（供去重）。
    pub revision: String,
    /// `web-session-meta.json` 是否已存在；`false` 时前端可将旧版 localStorage 数据一次性迁入。
    pub exists: bool,
    pub state: WebSessionMeta,
}

/// `web/session_meta_updated` 的方法标记：持久化变更后 core 扇出给其余已订阅连接。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WebSessionMetaUpdated;

impl Method for WebSessionMetaUpdated {
    const NAME: &'static str = "web/session_meta_updated";
    type Params = WebSessionMetaDocument;
    type Result = crate::methods::Empty;
    crate::method::json_codec!();
}

impl ServerNotification for WebSessionMetaUpdated {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shapes() {
        assert_eq!(<WebStateGet as Method>::NAME, "web/state");
        assert_eq!(<WebStateSave as Method>::NAME, "web/state_save");
        assert_eq!(<WebStateUpdated as Method>::NAME, "web/state_updated");
        assert_eq!(<WebSessionMetaGet as Method>::NAME, "web/session_meta");
        assert_eq!(
            <WebSessionMetaPatch as Method>::NAME,
            "web/session_meta_patch"
        );
        assert_eq!(
            <WebSessionMetaUpdated as Method>::NAME,
            "web/session_meta_updated"
        );
        assert_eq!(
            serde_json::to_value(WebStateGetParams {}).expect("可序列化"),
            json!({})
        );

        let document = WebStateDocument {
            revision: "ab".repeat(16),
            exists: true,
            state: WebState {
                theme: WebTheme::Dark,
                font_family: "Inter".into(),
                code_font_family: "JetBrains Mono".into(),
                font_size: 16,
                code_font_size: 14,
                chat_width: WebChatWidth::Wide,
                active_submit: WebSubmitAction::Interrupt,
                queue_on_enter: true,
                history_scope: WebHistoryScope::Off,
                notify: true,
                permission: SessionPermission::Workspace,
                thinking_detail: WebDetailLevel::Full,
                tool_detail: WebDetailLevel::Hidden,
                work_collapse: WebWorkCollapse::Never,
                widgets: false,
                sketches: false,
                sketch_style: WebSketchStyle::Clean,
                visual_boost: true,
                context_indicator: WebContextIndicator::Pie,
                auto_sort_workspaces: true,
                workspaces: vec!["/repo".into()],
            },
        };
        assert_eq!(
            serde_json::to_value(&document).expect("可序列化"),
            json!({
                "revision": "ab".repeat(16),
                "exists": true,
                "state": {
                    "theme": "dark",
                    "font_family": "Inter",
                    "code_font_family": "JetBrains Mono",
                    "font_size": 16,
                    "code_font_size": 14,
                    "chat_width": "wide",
                    "active_submit": "interrupt",
                    "queue_on_enter": true,
                    "history_scope": "off",
                    "notify": true,
                    "permission": "workspace",
                    "thinking_detail": "full",
                    "tool_detail": "hidden",
                    "work_collapse": "never",
                    "widgets": false,
                    "sketches": false,
                    "sketch_style": "clean",
                    "visual_boost": true,
                    "context_indicator": "pie",
                    "auto_sort_workspaces": true,
                    "workspaces": ["/repo"],
                },
            })
        );
        let round_trip: WebStateDocument =
            serde_json::from_value(serde_json::to_value(&document).expect("可序列化"))
                .expect("可反序列化");
        assert_eq!(round_trip, document);

        // 文件缺字段按默认值补齐；未知字段按写错的键名报错。
        let sparse: WebState =
            serde_json::from_value(json!({"theme": "light"})).expect("可反序列化");
        assert_eq!(sparse.history_scope, WebHistoryScope::Workspace);
        assert_eq!(sparse.work_collapse, WebWorkCollapse::Previous);
        assert!(!sparse.auto_sort_workspaces);
        assert_eq!(
            sparse,
            WebState {
                theme: WebTheme::Light,
                ..WebState::default()
            }
        );
        assert!(serde_json::from_value::<WebState>(json!({"thme": "light"})).is_err());
    }
}
