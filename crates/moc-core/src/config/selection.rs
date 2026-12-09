//! 用户主动选择的模型与固定偏好；所有前端共用，独立于静态配置与会话日志。

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use moc_i18n::t;

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    model: Option<String>,
    /// 使用历史，新到旧；每个单模型保留一条，Fusion 组合至多保留 `recent` 条。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recent: Vec<String>,
    /// 固定的裸模型 ID，按固定时间倒序；重复使用不会改变顺序。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pinned: Vec<String>,
    /// 按模型 ID（`provider/model`）记忆最近一次主动选择的思考等级；
    /// 不受 `[models] recent` 截断影响。采用 `BTreeMap` 保持 TOML 键序稳定，
    /// 条目随已删除模型自动清理，规模受已配置模型数约束。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    levels: BTreeMap<String, String>,
}

/// 一次读取 `model-selection.toml` 得到的完整快照。
#[derive(Default)]
pub(super) struct SelectionSnapshot {
    pub model: Option<String>,
    pub recent: Vec<String>,
    pub pinned: Vec<String>,
    pub levels: BTreeMap<String, String>,
}

fn read(home: &Path) -> Result<Selection, CoreError> {
    let text = super::editor::contents(&home.join("model-selection.toml"))?;
    toml::from_str(&text).map_err(|error| {
        CoreError::Config(t!("core.err.selection_invalid", error = error).into_owned())
    })
}

pub(super) fn load_snapshot(home: &Path) -> Result<SelectionSnapshot, CoreError> {
    let selection = read(home)?;
    Ok(SelectionSnapshot {
        model: selection.model,
        recent: selection.recent,
        pinned: selection.pinned,
        levels: selection.levels,
    })
}

pub fn load(home: &Path) -> Result<Option<String>, CoreError> {
    Ok(read(home)?.model)
}

/// 固定或取消固定裸模型 ID；不改变默认模型、使用顺序或思考等级。
/// 新固定项放在最前；重复固定保持原顺序。读改写与模型选择共用文件锁。
pub(super) fn set_pinned(home: &Path, model_id: &str, pinned: bool) -> Result<(), CoreError> {
    std::fs::create_dir_all(home)?;
    let _guard = crate::session::lock::SessionLockGuard::acquire(
        home.join("model-selection.lock"),
        "model-selection",
    )?;
    let mut selection = read(home)?;
    if selection.pinned.iter().any(|id| id == model_id) == pinned {
        return Ok(());
    }
    if pinned {
        selection.pinned.insert(0, model_id.to_owned());
    } else {
        selection.pinned.retain(|id| id != model_id);
    }
    write(home, &selection)
}

/// 记一次主动选择：`model` 换成本次；`recent` 先剔除与本次同 `key` 的旧条目
/// （同一模型的不同思考等级算一条），再前插。单模型保留历史以补足固定后的 Recent，
/// 条目数受用过的模型 ID 数量约束；Fusion 组合另截到 `limit` 条，避免组合数增长。
///
/// 读改写在同一把锁内完成后原子替换；并发选择以最后完成的写入为准。
pub fn save(
    home: &Path,
    selector: &str,
    limit: usize,
    key: impl Fn(&str) -> String,
) -> Result<(), CoreError> {
    save_with_levels(home, selector, limit, key, &[], |_| Vec::new())
}

/// 记一次主动选择并同步更新按模型思考等级映射。
/// 切换模型时不做全局剪枝，避免在单项目上下文下误删其他项目的专属模型记忆。
pub(super) fn save_with_levels(
    home: &Path,
    selector: &str,
    limit: usize,
    key: impl Fn(&str) -> String,
    level_updates: &[(String, String)],
    extract_levels: impl Fn(&str) -> Vec<(String, String)>,
) -> Result<(), CoreError> {
    std::fs::create_dir_all(home)?;
    let _guard = crate::session::lock::SessionLockGuard::acquire(
        home.join("model-selection.lock"),
        "model-selection",
    )?;
    let mut selection = read(home)?;
    // 兼容旧版文件：把原有 model / recent 中尚未落入 `levels` 的模型等级按新到旧回填，
    // 避免某模型被挤出 recent 上限后丢失其上次思考等级。
    for existing in selection.model.iter().chain(selection.recent.iter()) {
        for (model_id, level) in extract_levels(existing) {
            selection.levels.entry(model_id).or_insert(level);
        }
    }
    let current = key(selector);
    selection.recent.retain(|entry| key(entry) != current);
    selection.recent.insert(0, selector.to_owned());
    let mut combos = 0;
    selection.recent.retain(|entry| {
        if limit == 0 {
            return false;
        }
        if !super::model::is_fusion_selector(entry) {
            return true;
        }
        combos += 1;
        combos <= limit
    });
    selection.model = Some(selector.to_owned());
    for (model_id, level) in level_updates {
        selection.levels.insert(model_id.clone(), level.clone());
    }
    write(home, &selection)
}

/// 从持久化记忆中清理已被配置移除的模型条目；文件不存在或无变化时不写盘。
pub(super) fn prune(
    home: &Path,
    retain_model: impl Fn(&str) -> bool,
    retain_selector: impl Fn(&str) -> bool,
) -> Result<(), CoreError> {
    if !home.join("model-selection.toml").exists() {
        return Ok(());
    }
    let _guard = crate::session::lock::SessionLockGuard::acquire(
        home.join("model-selection.lock"),
        "model-selection",
    )?;
    let mut selection = read(home)?;
    let old_recent = selection.recent.len();
    selection.recent.retain(|entry| retain_selector(entry));
    let old_pinned = selection.pinned.len();
    selection.pinned.retain(|id| retain_model(id));
    let old_levels = selection.levels.len();
    selection.levels.retain(|id, _| retain_model(id));
    let clear_model = selection
        .model
        .as_deref()
        .is_some_and(|selector| !retain_selector(selector));
    if clear_model {
        selection.model = None;
    }
    if clear_model
        || selection.recent.len() != old_recent
        || selection.pinned.len() != old_pinned
        || selection.levels.len() != old_levels
    {
        write(home, &selection)?;
    }
    Ok(())
}

fn write(home: &Path, selection: &Selection) -> Result<(), CoreError> {
    let text = toml::to_string(selection).map_err(|error| CoreError::Config(error.to_string()))?;
    super::editor::write_atomic(&home.join("model-selection.toml"), &text)
}

/// 首次升级时只用全局旧主模型初始化记忆，不覆盖用户已保存的选择。
pub(super) fn migrate(home: &Path, selector: &str) -> Result<(), CoreError> {
    std::fs::create_dir_all(home)?;
    let _guard = crate::session::lock::SessionLockGuard::acquire(
        home.join("model-selection.lock"),
        "model-selection",
    )?;
    let mut selection = read(home)?;
    if selection.model.is_none() {
        selection.model = Some(selector.to_owned());
        write(home, &selection)?;
    }
    Ok(())
}

/// 旧角色只在配置读取边界移除，不再进入运行时或设置目录。
pub(super) fn remove_legacy_roles(raw: &mut toml::Value) {
    if let Some(roles) = raw
        .get_mut("models")
        .and_then(|models| models.get_mut("roles"))
        .and_then(toml::Value::as_table_mut)
    {
        roles.remove("default");
        roles.remove("plan");
    }
}
