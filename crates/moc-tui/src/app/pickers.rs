use moc_i18n::t;

use super::App;
use super::ENGINES;
use super::EngineMenu;
use super::PermissionMenu;
use super::initial_fusion_draft;
use crate::modal::Modal;
use crate::modal::SessionScope;
use moc_protocol::ModelInfo;
use moc_protocol::SessionEngine;
use moc_protocol::SessionPermission;
use ratatui::layout::Rect;

impl App {
    /// 打开普通会话模型选择器。
    pub fn open_model_picker(&mut self) {
        let current = self
            .session
            .as_ref()
            .map_or_else(String::new, |session| session.model.clone());
        self.open_model_picker_for(current, &[], crate::modal::ModelTarget::Session);
        if self.read_only
            && let Some(Modal::Model { picker, .. }) = self.modal.as_mut()
        {
            picker.error = Some(t!("tui.status.read_only").into_owned());
        }
    }

    /// 打开 `/config` 的模型角色选择器：与 `Ctrl+P` 共用候选、搜索与思考等级。
    ///
    /// `specials` 是探索模型的继承选项，排在模型前面；
    /// 调用方必须已经确认 `models` 非空，否则这个字段应当退回文本编辑。
    pub fn open_config_model_picker(
        &mut self,
        path: Vec<String>,
        label: String,
        current: String,
        specials: &[(&str, String)],
    ) {
        self.open_model_picker_for(
            current,
            specials,
            crate::modal::ModelTarget::Config { path, label },
        );
    }

    /// 打开 `model://` 只读模型选择器：继承当前排序与记忆等级，不修改任何记忆或会话模型。
    pub(crate) fn open_model_uri_picker(
        &mut self,
        replace_range: std::ops::Range<usize>,
        initial_query: String,
    ) {
        self.open_readonly_model_picker(
            crate::modal::ModelTarget::ModelUri { replace_range },
            initial_query,
        );
    }

    /// 打开 `/compact` 只读压缩模型选择器：继承当前排序与记忆等级，不修改任何记忆或会话模型。
    pub(crate) fn open_compact_model_picker(
        &mut self,
        replace_range: std::ops::Range<usize>,
        initial_query: String,
    ) {
        self.open_readonly_model_picker(
            crate::modal::ModelTarget::CompactModel { replace_range },
            initial_query,
        );
    }

    fn open_readonly_model_picker(
        &mut self,
        target: crate::modal::ModelTarget,
        initial_query: String,
    ) {
        self.open_model_picker_for(String::new(), &[], target);
        if let Some(Modal::Model {
            entries,
            picker,
            level,
            ..
        }) = self.modal.as_mut()
            && !initial_query.is_empty()
        {
            picker.query = initial_query;
            picker.selected = 0;
            picker.offset = 0;
            let first = crate::modal::filtered_entries(entries, &picker.query)
                .first()
                .map(|(_, entry)| *entry);
            level.manual = first.and_then(|entry| {
                level
                    .remembered
                    .get(&entry.selector)
                    .cloned()
                    .or_else(|| crate::modal::default_level(&entry.levels))
            });
        }
    }

    pub(crate) fn open_model_picker_for(
        &mut self,
        current: String,
        specials: &[(&str, String)],
        target: crate::modal::ModelTarget,
    ) {
        if self.models.is_empty() {
            self.set_notice(t!("tui.event.no_models_hint").into_owned());
            return;
        }
        // 配置字段不列组合入口；会话与新会话模型都可以选 Fusion。
        let fusion_entry = matches!(
            target,
            crate::modal::ModelTarget::Session | crate::modal::ModelTarget::PlanExecution
        );
        // 标题生成角色默认关闭思考，避免未显式挑选等级时被附带最高思考等级。
        let prefer_off = matches!(
            &target,
            crate::modal::ModelTarget::Config { path, .. }
                if path.len() == 3
                    && path[0] == "models"
                    && path[1] == "roles"
                    && path[2] == "title"
        );
        let mut entries = Self::picker_entries(&self.models, specials, fusion_entry);
        if prefer_off {
            for entry in &mut entries {
                if !entry.levels.is_empty() && !entry.levels.iter().any(|l| l == "off") {
                    entry.levels.insert(0, "off".to_owned());
                }
            }
        }
        let models_start = specials.len() + usize::from(fusion_entry);
        entries[models_start..].sort_by(|a, b| {
            let rank = |entry: &crate::modal::ModelEntry| {
                self.recent_models
                    .rank(&entry.selector)
                    .unwrap_or(usize::MAX)
            };
            rank(a)
                .cmp(&rank(b))
                .then_with(|| a.provider().cmp(b.provider()))
                .then_with(|| a.name().cmp(b.name()))
                .then_with(|| a.selector.cmp(&b.selector))
        });

        // 当前值本身是规范 Fusion selector 时不能 rsplit：末尾的等级分隔符在
        // sidekick 侧，整体应高亮 Fusion 特殊项而不是某个模型；若本身是裸模型 ID（含带冒号模型名）则不拆等级。
        let (current_id, current_level) = if crate::modal::parse_fusion(&current).is_some() {
            (crate::modal::FUSION_ENTRY_SELECTOR, None)
        } else if entries.iter().any(|entry| entry.selector == current) {
            (current.as_str(), None)
        } else {
            current
                .rsplit_once(':')
                .map_or((current.as_str(), None), |(id, level_text)| {
                    (id, Some(level_text))
                })
        };
        let selected = entries
            .iter()
            .position(|entry| entry.selector == current_id)
            .unwrap_or(0);
        let mut level = crate::modal::LevelState {
            prefer_off,
            ..Default::default()
        };
        // 非标题角色预填按模型持久化的思考等级，切到任意候选模型都能恢复上次选择。
        if !prefer_off {
            for entry in &entries {
                if let Some(saved) = self.model_levels.get(&entry.selector)
                    && entry.levels.iter().any(|candidate| candidate == saved)
                {
                    level
                        .remembered
                        .insert(entry.selector.clone(), saved.clone());
                }
            }
        }
        // 当前值已写明等级且条目支持时直接保留；否则非标题角色优先用该模型记忆等级，
        // 再退回默认策略（标题角色为 off，其余为最高等级）。
        if crate::modal::parse_fusion(&current).is_none()
            && let Some(entry) = entries.get(selected)
        {
            if let Some(level_text) = current_level
                && entry.levels.iter().any(|candidate| candidate == level_text)
            {
                level.manual = Some(level_text.to_owned());
            } else if !prefer_off
                && let Some(saved) = level.remembered.get(&entry.selector).cloned()
            {
                level.manual = Some(saved);
            }
        }
        let picker = crate::modal::PickerState {
            selected,
            ..Default::default()
        };
        // Session 目标有 Fusion 特殊项：草稿优先取当前组合或配置默认。
        let detail = crate::modal::DetailState {
            fusion: if fusion_entry {
                initial_fusion_draft(self, &current)
            } else {
                Default::default()
            },
            ..Default::default()
        };
        self.set_modal(Some(Modal::Model {
            entries,
            current,
            picker,
            level,
            detail,
            target,
        }));
    }

    /// 选择器候选：Fusion 特殊项与角色伪值排在模型前面，
    /// 模型带上各自的思考等级与上下文窗口。
    pub(super) fn picker_entries(
        models: &[ModelInfo],
        specials: &[(&str, String)],
        fusion_entry: bool,
    ) -> Vec<crate::modal::ModelEntry> {
        let mut entries = Vec::with_capacity(models.len() + specials.len() + 1);
        if fusion_entry {
            entries.push(crate::modal::ModelEntry {
                selector: crate::modal::FUSION_ENTRY_SELECTOR.to_owned(),
                label: "Fusion".to_owned(),
                display_name: t!("tui.picker.fusion_name").into_owned(),
                levels: Vec::new(),
                context_window: None,
                max_output_tokens: None,
                inputs: Vec::new(),
                pricing: None,
                pricing_origin: None,
                fast_mode: false,
            });
        }
        for (selector, label) in specials {
            entries.push(crate::modal::ModelEntry {
                selector: (*selector).to_owned(),
                label: label.clone(),
                display_name: String::new(),
                levels: Vec::new(),
                context_window: None,
                max_output_tokens: None,
                inputs: Vec::new(),
                pricing: None,
                pricing_origin: None,
                fast_mode: false,
            });
        }
        entries.extend(models.iter().map(|model| crate::modal::ModelEntry {
            selector: model.id.clone(),
            label: model.id.clone(),
            display_name: model.display_name.clone(),
            levels: model.thinking_levels.clone().unwrap_or_else(|| {
                crate::modal::DEFAULT_LEVELS
                    .iter()
                    .map(|level| (*level).to_owned())
                    .collect()
            }),
            context_window: model.context_window,
            max_output_tokens: model.max_output_tokens,
            inputs: model.inputs.clone(),
            pricing: model.pricing,
            pricing_origin: model.pricing_origin.clone(),
            fast_mode: model.fast_mode,
        }));
        entries
    }

    /// 打开就地引擎菜单：高亮当前引擎，并让出可能叠在输入框上方的补全菜单。
    /// 会话跑过第一条提示后引擎锁定，菜单不再提供。
    pub fn open_engine_menu(&mut self) {
        let Some(session) = self.session.as_ref() else {
            self.set_notice(t!("tui.common.no_session").into_owned());
            return;
        };
        if session.engine_locked {
            self.set_notice(t!("tui.event.engine_locked_notice").into_owned());
            return;
        }

        self.completion = None;
        self.permission_menu = None;
        let engines: Vec<SessionEngine> = self.engines().collect();
        let current = self.session.as_ref().map(|session| session.engine);
        self.engine_menu = Some(EngineMenu {
            selected: current
                .and_then(|engine| engines.iter().position(|candidate| *candidate == engine))
                .unwrap_or(0),
            items: engines,
            area: Rect::default(),
        });
    }

    /// 命令行可直接选择 YOLO，图例菜单只在当前 Full 一行显示开关。
    pub fn permission_choices(&self) -> impl Iterator<Item = SessionPermission> + '_ {
        self.sandbox_modes.iter().copied().chain(
            self.permission_options
                .as_ref()
                .filter(|options| options.available(SessionPermission::Yolo))
                .map(|_| SessionPermission::Yolo),
        )
    }

    pub fn choose_initial_permission(
        &mut self,
        mut params: moc_protocol::SessionNewParams,
        options: moc_protocol::SessionPermissionOptionsResult,
    ) {
        params.permission = Some(options.default_mode);
        params.policy_version = Some(options.version.clone());
        if !options.available(options.default_mode) {
            let reason = options
                .modes
                .iter()
                .find(|item| item.mode == options.default_mode)
                .and_then(|item| item.reason.as_deref());
            self.set_notice(match reason {
                Some(reason) => t!("tui.menu.perm_choose", reason = reason),
                None => t!("core.err.permission_unavailable"),
            });
        }
        self.install_permission_options(options);
        self.pending_permission = Some(params);
        self.open_permission_menu();
    }
    pub fn install_permission_options(
        &mut self,
        options: moc_protocol::SessionPermissionOptionsResult,
    ) {
        self.sandbox_modes = options
            .modes
            .iter()
            .filter(|item| item.available && item.mode != SessionPermission::Yolo)
            .map(|item| item.mode)
            .collect();
        self.permission_options = Some(options);
    }

    /// 只显示服务端确认可用的模式，严格读取与 YOLO 都是本行开关。
    pub fn open_permission_menu(&mut self) {
        let Some(permission) = self
            .session
            .as_ref()
            .map(|session| session.permission)
            .or_else(|| self.pending_permission.as_ref()?.permission)
        else {
            self.set_notice(t!("tui.common.no_session").into_owned());
            return;
        };
        if self.sandbox_modes.is_empty() {
            self.set_notice(t!("tui.event.no_perm_modes").into_owned());
            return;
        }
        self.completion = None;
        self.engine_menu = None;
        let mut modes = Vec::new();
        if self.sandbox_modes.contains(&SessionPermission::Full) {
            modes.push(if permission == SessionPermission::Yolo {
                permission
            } else {
                SessionPermission::Full
            });
        }
        let normal = self.sandbox_modes.contains(&SessionPermission::Workspace);
        let strict = self
            .sandbox_modes
            .contains(&SessionPermission::WorkspaceOnly);
        if normal || strict {
            modes.push(
                if strict && (permission == SessionPermission::WorkspaceOnly || !normal) {
                    SessionPermission::WorkspaceOnly
                } else {
                    SessionPermission::Workspace
                },
            );
        }
        #[cfg(target_os = "linux")]
        if self.sandbox_modes.contains(&SessionPermission::Landlock) {
            modes.push(SessionPermission::Landlock);
        }
        if modes.is_empty() {
            self.set_notice(t!("tui.event.no_perm_modes"));
            return;
        }
        let selected = modes
            .iter()
            .position(|mode| *mode == permission)
            .unwrap_or(0);
        self.permission_menu = Some(PermissionMenu {
            selected,
            items: modes,
            area: Rect::default(),
        });
    }

    /// 特性 flag 允许使用的引擎清单（[`ENGINES`] 顺序）。
    pub fn engines(&self) -> impl Iterator<Item = SessionEngine> + '_ {
        ENGINES
            .iter()
            .copied()
            .filter(|engine| self.features.engine_available(*engine))
    }

    /// 打开会话恢复选择器（列表由调用方异步填充后更新）。
    pub fn open_session_picker(&mut self) {
        self.set_modal(Some(Modal::Sessions {
            sessions: Vec::new(),
            cwd: self.startup_cwd.clone(),
            scope: SessionScope::default(),
            picker: crate::modal::PickerState {
                loading: true,
                ..Default::default()
            },
        }));
    }

    /// 打开消息回退选择器；数据由调用方异步加载。
    pub fn open_rewind(&mut self) {
        self.set_modal(Some(Modal::Rewind {
            state: crate::modal::RewindState::default(),
        }));
    }
}
