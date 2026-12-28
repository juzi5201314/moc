//! 引擎、权限菜单与模型选择显示。

use moc_i18n::t;

use super::{App, LegendItem, LegendMenu, engine_label};
use moc_protocol::methods::{SessionEngine, SessionPermission};

impl LegendItem for SessionEngine {
    fn label(&self, _active: bool) -> &'static str {
        engine_label(*self)
    }

    fn description(&self) -> std::borrow::Cow<'static, str> {
        match self {
            SessionEngine::Standard => t!("tui.menu.engine_standard"),
            SessionEngine::Ptc => t!("tui.menu.engine_ptc"),
            SessionEngine::ClmExperimental => t!("tui.menu.engine_clm"),
        }
    }
}

impl LegendItem for SessionPermission {
    fn label(&self, active: bool) -> &'static str {
        match self {
            SessionPermission::Full if active => "full  YOLO [ ]",
            SessionPermission::Yolo => "full  YOLO [x]",
            SessionPermission::Workspace => "workspace  strict [ ]",
            SessionPermission::WorkspaceOnly => "workspace  strict [x]",
            mode => mode.as_str(),
        }
    }

    fn description(&self) -> std::borrow::Cow<'static, str> {
        match self {
            SessionPermission::Full => t!("tui.menu.perm_full"),
            SessionPermission::Yolo => t!("tui.menu.perm_yolo"),
            SessionPermission::Workspace => t!("tui.menu.perm_workspace"),
            SessionPermission::WorkspaceOnly => t!("tui.menu.perm_workspace_only"),
            SessionPermission::Landlock => t!("tui.menu.perm_landlock"),
        }
    }
}

impl LegendMenu<SessionPermission> {
    /// 空格切换高亮行，鼠标仅在开关文字范围内切换；普通选行不改变 YOLO。
    pub fn permission_toggle(
        &self,
        active: SessionPermission,
        click: Option<(u16, u16)>,
    ) -> Option<SessionPermission> {
        let index = match click {
            Some((column, row)) => {
                let x =
                    column.checked_sub(self.area.x + 1 + crate::render::overlay::CARD_PAD_X + 2)?;
                let offset = if active.is_unsandboxed() {
                    "full  ".len()
                } else {
                    "workspace  ".len()
                };
                if !(offset..active.label(true).len()).contains(&usize::from(x)) {
                    return None;
                }
                self.entry_at(column, row)?
            }
            None => self.selected,
        };
        if self.items.get(index) != Some(&active) {
            return None;
        }
        match active {
            SessionPermission::Full => Some(SessionPermission::Yolo),
            SessionPermission::Yolo => Some(SessionPermission::Full),
            SessionPermission::Workspace => Some(SessionPermission::WorkspaceOnly),
            SessionPermission::WorkspaceOnly => Some(SessionPermission::Workspace),
            _ => None,
        }
    }
}

impl<T> LegendMenu<T> {
    /// 命中的条目下标；点在边框、说明行和菜单外返回 `None`。
    pub fn entry_at(&self, column: u16, row: u16) -> Option<usize> {
        if !self.area.contains((column, row).into()) {
            return None;
        }
        let index = usize::from(row.checked_sub(self.area.y.saturating_add(1))?);
        (index < self.items.len()).then_some(index)
    }
}

/// Fusion 配置卡的初始草稿：当前 selector 本身是 Fusion 就复用它的两侧；
/// 否则取 `config/get` 下发的 `models.fusion` 默认；都没有就把非 Fusion 的
/// 当前值放进 lead，sidekick 留空待选。
pub fn initial_fusion_draft(app: &App, current: &str) -> crate::modal::FusionDraft {
    if let Some((lead, sidekick)) = crate::modal::parse_fusion(current) {
        return crate::modal::FusionDraft {
            lead: lead.to_owned(),
            sidekick: sidekick.to_owned(),
        };
    }
    if let Some(defaults) = &app.fusion_defaults {
        return crate::modal::FusionDraft {
            lead: defaults.lead.clone(),
            sidekick: defaults.sidekick.clone(),
        };
    }
    crate::modal::FusionDraft {
        lead: current.to_owned(),
        sidekick: String::new(),
    }
}

/// 模型展示名：选择串即 `供应商/模型:等级`，思考关闭时省掉 `:off` 后缀；
/// 规范 Fusion selector 展示为 `Fusion · lead + sidekick`。
pub fn model_selector_label(selector: &str) -> String {
    if let Some((lead, sidekick)) = crate::modal::parse_fusion(selector) {
        return format!(
            "Fusion · {} + {}",
            lead.strip_suffix(":off").unwrap_or(lead),
            sidekick.strip_suffix(":off").unwrap_or(sidekick)
        );
    }
    selector.strip_suffix(":off").unwrap_or(selector).to_owned()
}
