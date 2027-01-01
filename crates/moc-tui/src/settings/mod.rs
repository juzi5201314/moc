//! /config：字段树、按字段类型选用的编辑控件、模型候选勾选、维护预览与工作区管理。

mod controls;
mod editors;
mod forms;
mod providers;
mod render;

#[doc(hidden)]
pub use providers::{ProviderAction, Providers, TAB as PROVIDERS_TAB};
use providers::{ModelSubTab, ProviderSubTab};

use crate::{
    app::{App, ConfigWrite},
    modal::ModelScroll,
    protocol::{AppEvent, EmbeddedConnection},
    widgets::prompt::PromptState,
};
pub use controls::{Control, EVIDENCE_ROLE, PickAction};
use crossterm::event::{KeyCode, KeyModifiers};
use editors::{Editor, Outcome, TextEditor};
use moc_i18n::t;
use moc_protocol::{
    CatalogModel, ConfigAction, ConfigField, ConfigManage, ConfigReply, ConfigScope, FieldKind,
    MaintenanceReport, SettingsDocument,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub use render::draw;

/// 选项卡 ID（locale 键后缀）；字段归属按路径推断，与 core 字段目录一致。
pub const TABS: &[&str] = &[
    "models",
    "swarm",
    "providers",
    "instructions",
    "skills",
    "tools",
    "sandbox",
    "worktree",
    "context",
    "session",
    "mcp",
    "ui",
    "plugins",
    "network",
];

/// 编译期查找指定选项卡在 [`TABS`] 中的索引，避免顺序调整时硬编码下标漂移。
pub(super) const fn tab_index(target: &str) -> usize {
    let target = target.as_bytes();
    let mut i = 0;
    while i < TABS.len() {
        let candidate = TABS[i].as_bytes();
        if candidate.len() == target.len() {
            let mut j = 0;
            let mut eq = true;
            while j < target.len() {
                if candidate[j] != target[j] {
                    eq = false;
                    break;
                }
                j += 1;
            }
            if eq {
                return i;
            }
        }
        i += 1;
    }
    panic!("TABS 缺少目标选项卡");
}

/// 字段路径所属的选项卡 ID；分派规则与 core `catalog` 的 tab 分配一致。
fn tab_of(path: &[String]) -> &'static str {
    match path.first().map(String::as_str) {
        Some("providers") => "providers",
        Some("tools" | "web_fetch") => "tools",
        Some("sandbox") => "sandbox",
        Some("worktree") => "worktree",
        Some("compaction" | "limits") => "context",
        Some("context_files" | "system_prompt" | "git") => "instructions",
        Some("defaults" | "agents" | "models") => "models",
        Some("swarm") => "swarm",
        Some("skills") => "skills",
        Some("mcp") => "mcp",
        Some("plugins") => "plugins",
        Some("network") => "network",
        // 界面语言与 TUI 偏好同属「UI」页（Web 放在 General 的 Theme 下方）。
        Some("tui" | "language") => "ui",
        _ => "session",
    }
}

/// 选项卡展示名（全 locale 统一英文 Title Case）。
pub(super) fn tab_title(tab: &str) -> &str {
    match tab {
        "models" => "Models",
        "swarm" => moc_i18n::try_translate(moc_i18n::locale(), "core.config.tabs.swarm")
            .expect("蜂群标签已注册"),
        "providers" => "Providers",
        "instructions" => "Instructions",
        "skills" => "Skills",
        "tools" => "Tools",
        "sandbox" => "Sandbox",
        "worktree" => moc_i18n::try_translate(moc_i18n::locale(), "core.config.tabs.worktree")
            .unwrap_or("Worktrees"),
        "context" => "Context",
        "session" => "Session",
        "mcp" => "MCP",
        "ui" => "UI",
        "plugins" => "Plugins",
        "network" => "Network",
        other => other,
    }
}

pub struct SettingsPanel {
    pub id: u64,
    pub cwd: String,
    /// 当前编辑的配置作用域（Global / Project，可按 `s` 切换）。
    pub scope: ConfigScope,
    pub data: Option<SettingsDocument>,
    pub tui: Value,
    pub effective: Value,
    pub fields: Vec<ConfigField>,
    /// 与 `fields` 一一对应的编辑控件；[`SettingsPanel::rebuild`] 同步生成。
    pub controls: Vec<Control>,
    /// 当前选项卡展开后的可见行：分组头 + 字段。
    pub rows: Vec<Row>,
    /// 用户折叠的顶层分组（顶层默认展开）。
    pub collapsed: BTreeSet<String>,
    /// 用户展开的嵌套分组（嵌套与高级参数分组默认折叠）。
    pub expanded: BTreeSet<String>,
    pub tab: usize,
    pub selected: usize,
    pub offset: usize,
    /// 字段列表的滚动约束；真实可见行数由绘制层回写。
    pub scroll: ModelScroll,
    /// 保留坐标，在最终布局上计算悬停，避免滚动后残留旧命中。
    pub pointer: Option<ratatui::layout::Position>,
    pub filter: String,
    /// 正在进行的编辑：行内单行输入或弹窗控件。
    pub edit: Option<EditState>,
    pub error: Option<String>,
    pub message: Option<String>,
    pub busy: bool,
    pub hits: Vec<(ratatui::layout::Rect, Hit)>,
    pub pending: Option<tokio::task::AbortHandle>,
    pub view: View,
    pub providers: Providers,
    /// 进程内的改动历史；仅保存在内存中，不持久化。
    pub history: History,
    /// 撤回／重做的提示语，写入完成后仍然保留。
    pub outcome: Option<String>,
}

/// 请求类型：决定回执如何落到面板上。
#[derive(Clone)]
pub enum Job {
    /// 读取当前范围的配置文件。
    Load,
    /// 写入配置文件并让核心立即生效。
    Save,
    /// 拉取供应商的模型目录（附带请求序号）。
    Models(u64),
    /// 测试供应商连通性。
    TestProvider(u64),
    TestDecision(u64),
    /// 仅更新发起请求的选择框，不占用面板读写状态。
    ExecutableChoices(tokio::task::Id),
    /// 检测所选或自定义 bash shell 的可用性，通过后再写入配置。
    TestShell {
        path: Vec<String>,
        label: String,
        shell: String,
        from_custom: bool,
    },
    /// 存储维护的预览或执行结果。
    Maintenance,
    /// 手动刷新在线模型价格目录。
    RefreshPricing,
    /// 确认卡片批准的一次性写入。
    Update,
}

/// 改动落在哪一份配置上。
#[derive(Clone, Copy)]
enum Store {
    /// 本进程的界面偏好（界面页）。
    Tui,
    /// 核心的配置文件（其余各页）。
    Core,
}

impl Store {
    /// 界面偏好的字段路径以 `tui` 开头。
    fn of(path: &[String]) -> Self {
        if path.first().is_some_and(|part| part == "tui") {
            Store::Tui
        } else {
            Store::Core
        }
    }
}

/// 一次改动的快照：撤回时整体恢复。
#[derive(Clone)]
pub struct Snapshot {
    pub document: Value,
    pub tui: Value,
    /// 这次改动做了什么，用于选中项与提示文案。
    pub label: String,
}

/// 进程内的撤回与重做栈。
#[derive(Default)]
pub struct History {
    pub undo: Vec<Snapshot>,
    pub redo: Vec<Snapshot>,
}

impl History {
    /// 记录一条快照：`undo` 为真时是新的改动，进撤回栈并清空重做栈；
    /// 否则是撤回/重做过程中把当前状态推回另一侧。
    fn put(&mut self, snapshot: Snapshot, undo: bool) {
        if undo {
            self.redo.clear();
        }
        let stack = if undo { &mut self.undo } else { &mut self.redo };
        if stack.len() >= HISTORY_LIMIT {
            stack.remove(0);
        }
        stack.push(snapshot);
    }

    /// 把刚取出、尚未应用的快照放回原来的栈。
    ///
    /// 撤回/重做因保存进行中而放弃时必须走这里：走 [`History::put`] 等于声明
    /// 「发生了一次新改动」，会顺手清空重做栈——撤回被放弃却把重做历史丢了。
    #[cfg(test)]
    fn restore(&mut self, snapshot: Snapshot, undo: bool) {
        let stack = if undo { &mut self.undo } else { &mut self.redo };
        stack.push(snapshot);
    }
}

/// 撤回栈与重做栈共享的上限；超出后丢弃最早的记录。
const HISTORY_LIMIT: usize = 100;

/// 分组链的一项：`(分组键, 标题, 分组路径, 可删除路径)`。
type GroupPath = (String, String, Vec<String>, Option<Vec<String>>);

/// 字段树的一行。
pub struct Row {
    /// 缩进层级。
    pub depth: u8,
    pub kind: RowKind,
}
pub enum RowKind {
    Group(Group),
    /// 指向 [`SettingsPanel::fields`] 的下标。
    Field(usize),
    Action(ProviderAction),
}
/// 可折叠分组：供应商、模型、模型角色与按用途划分的设置组。
pub struct Group {
    pub key: String,
    pub title: String,
    pub detail: String,
    /// 分组在配置里的路径：决定说明文案与右侧摘要。
    pub grouping: Vec<String>,
    /// 删除整组时提交的配置路径；`None` 表示该分组不可删除。
    pub path: Option<Vec<String>>,
}
/// 编辑态：行内单行输入，或带标题的弹窗控件。
pub struct EditState {
    pub target: EditTarget,
    pub editor: Editor,
    /// 弹窗编辑；`false` 为原地行内编辑。
    pub popup: bool,
    pub title: String,
    /// 弹窗正文上方的说明；空串不显示。
    pub note: String,
}

pub enum View {
    Fields,
    /// 维护预览清单有自己的视口偏移，不与字段列表共用 `offset`。
    Maintenance {
        report: MaintenanceReport,
        offset: usize,
    },
    Confirm {
        text: String,
        action: ConfirmAction,
    },
}
pub enum EditTarget {
    Field(Vec<String>),
    /// 选中 Azure 端点后填写 `api_version`；路径指向 `providers.<p>.endpoint`。
    Azure(Vec<String>),
    /// 选中 Google Vertex AI 端点后填写 `project/location`；路径指向 `providers.<p>.endpoint`。
    VertexAi(Vec<String>),
    /// 单选列表里选「自定义…」后填写自由文本（如 `session.title_language`）。
    CustomValue(Vec<String>),
    Model(String),
    /// 克隆供应商为新 ID。
    CloneProvider(String),
    RenameProvider(String),
    /// 克隆模型为新 ID（provider_id, source_model_id）。
    CloneModel(String, String),
    /// 重命名现有模型 ID（provider_id, old_model_id）。
    RenameModel(String, String),
    /// 在 Models 子页按关键词过滤已添加模型。
    ModelFilter,
    Mcp,
    ModelDefaults,
    Filter,
}
pub enum ConfirmAction {
    Remove(Vec<String>),
    Run(ConfigAction),
}
#[derive(Clone)]
pub enum Hit {
    Tab(usize),
    /// 字段树行。
    Row(usize),
    /// 供应商列表（末行是新建入口）。
    Provider(usize),
    /// 新建供应商表单控件。
    ProviderInput(usize),
    ProviderAction(ProviderAction),
    /// 供应商详情子页签（Models / Connection / Params）。
    ProviderSubTab(ProviderSubTab),
    /// 模型详情子页签（General / Runtime / Compat / Params）。
    ModelSubTab(ModelSubTab),
    /// 获取模型弹窗里的第 N 个候选行。
    DiscoveryItem(usize),
    /// 参数添加弹窗里的第 N 个候选行。
    ParamPickItem(usize),
    /// 提示条/弹窗 footer 上的键位：等价于按下该键，编辑态下同样生效
    /// （提示条描述的正是当前编辑器接受的键）。
    Hint(KeyCode, KeyModifiers),
    /// 编辑弹窗里的第 N 行（候选、清单项、键值行）。
    Item(usize),
    /// 点击弹窗外部或关闭按钮。
    DismissPopup,
    /// 滚动条点击：目标是视口偏移，不动光标。
    Scroll(usize),
}

impl Drop for SettingsPanel {
    fn drop(&mut self) {
        if let Some(task) = self.pending.take() {
            task.abort();
        }
    }
}

pub fn open(app: &mut App, connection: &EmbeddedConnection) {
    if app.settings.is_some() {
        return;
    }
    app.next_config_id += 1;
    let tui = serde_json::to_value(&app.preferences).expect("TUI 配置可序列化");
    let cwd = app
        .session
        .as_ref()
        .map(|session| session.cwd.clone())
        .unwrap_or_else(|| app.startup_cwd.clone());
    let mut panel = SettingsPanel {
        id: app.next_config_id,
        cwd: cwd.clone(),
        scope: ConfigScope::Global,
        data: None,
        tui: tui.clone(),
        effective: json!({}),
        fields: Vec::new(),
        controls: Vec::new(),
        rows: Vec::new(),
        collapsed: BTreeSet::new(),
        expanded: BTreeSet::new(),
        tab: if app.session.is_none() { 1 } else { 0 },
        selected: 0,
        offset: 0,
        scroll: Default::default(),
        pointer: None,
        filter: String::new(),
        edit: None,
        error: None,
        message: None,
        busy: false,
        hits: Vec::new(),
        pending: None,
        view: View::Fields,
        providers: Providers::default(),
        history: History::default(),
        outcome: None,
    };
    if !app.saving_config() {
        panel.ensure_loaded(app, connection);
    }
    app.settings = Some(panel);
    app.completion = None;
}

mod editing;
mod history;
mod navigation;

impl SettingsPanel {}

/// 普通代理角色与蜂群偏好共用模型选择器，但各自保留可选伪值。
fn model_role(path: &[String]) -> Option<&str> {
    match path {
        [root, models, _] if root == "swarm" && models == "models" => Some("swarm"),
        [root, roles, role]
            if root == "models"
                && roles == "roles"
                && moc_shared::model::CHAT_ROLES
                    .iter()
                    .any(|(key, _)| role == key) =>
        {
            Some(role)
        }
        _ => None,
    }
}

/// 设置与看板的按类型选模共用角色引用，单人成员的模型选择仍只覆盖当前成员。
pub(crate) fn swarm_role_options() -> [(&'static str, String); 3] {
    [
        ("role:explore", "Explore"),
        ("role:browser", "Browser"),
        ("role:title", "Session Title"),
    ]
    .map(|(selector, role)| {
        let label = t!("tui.settings.role_follow", role = role).into_owned();
        (selector, label)
    })
}

/// 角色伪值选项：排在真实模型前面；Fusion 选择不受影响。
fn role_specials(role: &str) -> Vec<(&'static str, String)> {
    match role {
        "swarm" => {
            let mut options = vec![("inherit", t!("tui.swarm.inherit_coordinator").into_owned())];
            options.extend(swarm_role_options());
            options
        }
        "approval" => vec![("none", t!("tui.settings.role_none").into_owned())],
        "plan_reviewer" | "boost_worker" | "boost_improver" => {
            vec![("inherit", t!("tui.settings.role_main").into_owned())]
        }
        "explore" | "browser" => vec![
            ("inherit", t!("tui.settings.role_parent").into_owned()),
            ("none", t!("tui.settings.role_none").into_owned()),
        ],
        "title" => vec![
            ("inherit", t!("tui.settings.role_main").into_owned()),
            ("local", t!("tui.settings.role_title_local").into_owned()),
        ],
        _ => vec![],
    }
}

fn matches_filter(field: &ConfigField, filter: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    let filter = filter.to_lowercase();
    field.path.join(".").to_lowercase().contains(&filter)
        || field.label.to_lowercase().contains(&filter)
        || field.description.to_lowercase().contains(&filter)
        || field.tab.to_lowercase().contains(&filter)
}

/// 工具分组标题：配置键 → 用户能看懂的用途。
fn tool_title(key: &str) -> Option<String> {
    let key = match key {
        "ptc" => "ptc",
        "output" => "output",
        "bash" => "bash",
        "read" => "read",
        "edit" => "edit",
        "write" => "write",
        "grep" => "grep",
        "find" => "find",
        "todo" => "todo",
        "job" => "job",
        "browser" => "browser",
        "report" => "report",
        _ => return None,
    };
    Some(t!(format!("tui.tools.{key}")).into_owned())
}

/// 工具内的二级分组；目前只有 bash 的资源限制需要和超时、日志等字段分开。
fn tool_subgroup_title(key: &str) -> Option<String> {
    match key {
        "limits" => Some(t!("tui.tools.limits").into_owned()),
        _ => None,
    }
}

/// MCP 服务的连接摘要：本地命令或远程地址。
fn server_address(server: &Value) -> String {
    if let Some(command) = server
        .get("command")
        .and_then(Value::as_str)
        .filter(|command| !command.is_empty())
    {
        return t!("tui.mcp.local", command = command).into_owned();
    }
    match server
        .get("url")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
    {
        Some(url) => t!("tui.mcp.remote", url = url).into_owned(),
        None => String::new(),
    }
}

mod interaction;
pub use interaction::handle_key;
pub use interaction::mouse;
pub use interaction::paste;
mod persistence;
pub use persistence::apply_model_role;
pub use persistence::browser_test_response;
pub use persistence::finish_save;
pub use persistence::response;

pub(crate) fn adopt_for_test(
    app: &mut App,
    connection: &EmbeddedConnection,
    document: SettingsDocument,
    keep_local: bool,
) {
    persistence::adopt(app, connection, document, keep_local);
}

impl SettingsPanel {
    pub(crate) fn set_value_for_test(&mut self, path: &[String], value: Value) {
        self.set_value(path, value);
    }

    pub(crate) fn put_for_test(&mut self, path: &[String], value: Option<Value>) {
        self.put(path, value);
    }

    pub(crate) fn rename_provider_for_test(&mut self, old: &str, new: &str) -> anyhow::Result<()> {
        self.rename_provider(old, new)
    }

    pub(crate) fn select_path_for_test(&mut self, path: &[String]) {
        self.select_path(path);
    }

    pub(crate) fn snapshot_for_test(&self, label: &str) -> Snapshot {
        self.snapshot(label)
    }
}

pub fn get<'a>(value: &'a Value, path: &[String]) -> Option<&'a Value> {
    let mut value = value;
    for part in path {
        value = value.get(part)?;
    }
    Some(value)
}
pub fn set(value: &mut Value, path: &[String], new: Value) {
    if path.is_empty() {
        *value = new;
        return;
    }
    if !value.is_object() {
        *value = json!({});
    }
    let object = value.as_object_mut().expect("对象");
    if path.len() == 1 {
        object.insert(path[0].clone(), new);
    } else {
        set(
            object.entry(path[0].clone()).or_insert_with(|| json!({})),
            &path[1..],
            new,
        );
    }
}
pub fn remove(value: &mut Value, path: &[String]) {
    if let Some((last, parents)) = path.split_last() {
        let mut value = value;
        for parent in parents {
            let Some(next) = value.get_mut(parent) else {
                return;
            };
            value = next;
        }
        if let Some(object) = value.as_object_mut() {
            object.remove(last);
        }
    }
}

#[cfg(test)]
mod tests;
