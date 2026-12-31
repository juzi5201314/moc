//! WebUI 侧栏会话工作流状态：`config_home()/web-session-meta.json`。
//!
//! 独立于面向人类手改的 `web.toml`，保存跨端口、跨浏览器与重启后不应丢失的工作流状态：
//! - 一次性提醒已读消隐（`dismissed_alerts`）与后台完成未读（`unread`）；
//! - 手动 Todo 置顶（`todos`）；
//! - 工作区排序、手动会话顺序与可恢复的旧版排序快照。
//!
//! 采用增量合并补丁（`patch`）+ 独立文件锁 + 原子重命名写入，避免多标签页乐观锁冲突；
//! 同时实施严格的数量上限、空项清理与字节硬上限，防止文件随历史会话无限膨胀。

use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::Path;

use moc_protocol::{
    WebDismissedAlerts, WebSessionMeta, WebSessionMetaDocument, WebSessionMetaPatchParams,
};

use super::editor::{revision, write_atomic};
use crate::CoreError;
use crate::session::lock::SessionLockGuard;

const FILE_NAME: &str = "web-session-meta.json";
const LOCK_NAME: &str = "web-session-meta.lock";
const DRAFT_SESSION: &str = "draft-session";

/// 单文件读写硬上限（512 KiB），防止极端长路径或异常写入导致磁盘文件无限膨胀。
pub const MAX_FILE_BYTES: usize = 512 * 1024;
/// 最多保留的工作区数量上限。
pub const MAX_WORKSPACES: usize = 256;
/// 单个工作区下最多记忆的排序会话数。
pub const MAX_SESSIONS_PER_CWD: usize = 256;
/// 全局跨工作区合计最多记忆的排序会话数。
pub const MAX_TOTAL_ORDERED_SESSIONS: usize = 2_000;
/// 最多保留的未读会话标记数。
pub const MAX_UNREAD: usize = 512;
/// 最多保留的手动 Todo 会话标记数。
pub const MAX_TODOS: usize = 512;
/// 最多保留的一次性提醒消隐记录数。
pub const MAX_DISMISSED_ALERTS: usize = 1_024;

const MAX_ID_LEN: usize = 256;
const MAX_PATH_LEN: usize = 2_048;

fn valid_id(raw: &str) -> bool {
    !raw.is_empty() && raw != DRAFT_SESSION && raw.len() <= MAX_ID_LEN
}

fn valid_path(raw: &str) -> bool {
    !raw.is_empty() && raw.len() <= MAX_PATH_LEN
}

fn dedup_valid(items: Vec<String>, predicate: fn(&str) -> bool) -> Vec<String> {
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if !predicate(&item) || !seen.insert(item.clone()) {
            continue;
        }
        out.push(item);
    }
    out
}

fn trim_keep_tail(items: &mut Vec<String>, limit: usize) {
    if items.len() > limit {
        let drop = items.len() - limit;
        items.drain(..drop);
    }
}

fn normalize_swarm_key(raw: String) -> Option<String> {
    if raw.is_empty() || raw.len() > MAX_ID_LEN {
        return None;
    }
    if raw.starts_with("swarm:interrupted:") && raw.ends_with(":paused") {
        return Some(raw[..raw.len() - ":paused".len()].to_owned());
    }
    Some(raw)
}

fn normalize_dismissed(raw: WebDismissedAlerts) -> Option<WebDismissedAlerts> {
    let outcome = raw
        .outcome
        .filter(|v| !v.is_empty() && v.len() <= MAX_ID_LEN);
    let (outcome_kind, outcome_at_ms) = if outcome.is_some() {
        (
            raw.outcome_kind
                .filter(|v| !v.is_empty() && v.len() <= MAX_ID_LEN),
            raw.outcome_at_ms,
        )
    } else {
        (None, None)
    };
    let swarm = raw.swarm.and_then(normalize_swarm_key);
    let plan = raw.plan.filter(|v| !v.is_empty() && v.len() <= MAX_ID_LEN);
    if outcome.is_none() && swarm.is_none() && plan.is_none() {
        return None;
    }
    Some(WebDismissedAlerts {
        outcome,
        outcome_kind,
        outcome_at_ms,
        swarm,
        plan,
    })
}

fn merge_dismissed(
    current: Option<&WebDismissedAlerts>,
    incoming: WebDismissedAlerts,
) -> Option<WebDismissedAlerts> {
    let incoming = normalize_dismissed(incoming)?;
    let mut next = current.cloned().unwrap_or_default();
    if incoming.outcome.is_some() {
        next.outcome = incoming.outcome;
        next.outcome_kind = incoming.outcome_kind;
        next.outcome_at_ms = incoming.outcome_at_ms;
    }
    if incoming.swarm.is_some() {
        next.swarm = incoming.swarm;
    }
    if incoming.plan.is_some() {
        next.plan = incoming.plan;
    }
    normalize_dismissed(next)
}

fn cap_order_by_cwd(
    order_by_cwd: &mut BTreeMap<String, Vec<String>>,
    workspace_order: &[String],
    recent_workspaces: &[String],
) {
    let old = std::mem::take(order_by_cwd);
    for (cwd, ids) in old {
        if !valid_path(&cwd) {
            continue;
        }
        let mut clean = dedup_valid(ids, valid_id);
        clean.truncate(MAX_SESSIONS_PER_CWD);
        if !clean.is_empty() {
            order_by_cwd.insert(cwd, clean);
        }
    }

    if order_by_cwd.len() > MAX_WORKSPACES {
        let mut preferred: Vec<String> = Vec::with_capacity(MAX_WORKSPACES);
        let mut seen = HashSet::with_capacity(MAX_WORKSPACES);
        for cwd in workspace_order.iter().chain(recent_workspaces.iter().rev()) {
            if order_by_cwd.contains_key(cwd) && seen.insert(cwd.clone()) {
                preferred.push(cwd.clone());
                if preferred.len() >= MAX_WORKSPACES {
                    break;
                }
            }
        }
        if preferred.len() < MAX_WORKSPACES {
            for cwd in order_by_cwd.keys() {
                if seen.insert(cwd.clone()) {
                    preferred.push(cwd.clone());
                    if preferred.len() >= MAX_WORKSPACES {
                        break;
                    }
                }
            }
        }
        let keep: HashSet<String> = preferred.into_iter().collect();
        order_by_cwd.retain(|cwd, _| keep.contains(cwd));
    }

    let mut total: usize = order_by_cwd.values().map(Vec::len).sum();
    if total > MAX_TOTAL_ORDERED_SESSIONS {
        let mut excess = total - MAX_TOTAL_ORDERED_SESSIONS;
        // 按工作区均匀削减尾部较旧的排序项，优先保留各工作区头部近期活跃会话。
        while excess > 0 {
            let max_len = order_by_cwd.values().map(Vec::len).max().unwrap_or(0);
            if max_len <= 1 {
                // 极端情况下逐个移除尾部工作区键
                let drop_keys: Vec<String> = order_by_cwd.keys().take(excess).cloned().collect();
                for key in drop_keys {
                    if let Some(removed) = order_by_cwd.remove(&key) {
                        excess = excess.saturating_sub(removed.len());
                    }
                }
                break;
            }
            let target_len = (max_len - 1).max(1);
            for ids in order_by_cwd.values_mut() {
                if excess == 0 {
                    break;
                }
                if ids.len() > target_len {
                    let cut = (ids.len() - target_len).min(excess);
                    ids.truncate(ids.len() - cut);
                    excess -= cut;
                }
            }
            total = order_by_cwd.values().map(Vec::len).sum();
            if total <= MAX_TOTAL_ORDERED_SESSIONS {
                break;
            }
        }
        order_by_cwd.retain(|_, ids| !ids.is_empty());
    }
}

fn cap_dismissed_alerts(
    dismissed: &mut BTreeMap<String, WebDismissedAlerts>,
    protected: &HashSet<&str>,
) {
    let old = std::mem::take(dismissed);
    for (id, entry) in old {
        if !valid_id(&id) {
            continue;
        }
        if let Some(normalized) = normalize_dismissed(entry) {
            dismissed.insert(id, normalized);
        }
    }
    if dismissed.len() <= MAX_DISMISSED_ALERTS {
        return;
    }
    let overflow = dismissed.len() - MAX_DISMISSED_ALERTS;
    // 优先保留被 Todo/未读关联及时间戳更新的消隐记录，淘汰最旧条目。
    let mut ranked: Vec<(bool, u64, String)> = dismissed
        .iter()
        .map(|(id, entry)| {
            (
                protected.contains(id.as_str()),
                entry.outcome_at_ms.unwrap_or(0),
                id.clone(),
            )
        })
        .collect();
    ranked.sort_unstable();
    for (_, _, id) in ranked.into_iter().take(overflow) {
        dismissed.remove(&id);
    }
}

/// 规整并裁剪全部字段到硬上限内，消除重复项、空项与越界数据。
pub fn normalize(state: &mut WebSessionMeta) {
    state.recent_workspaces = dedup_valid(std::mem::take(&mut state.recent_workspaces), valid_path);
    trim_keep_tail(&mut state.recent_workspaces, MAX_WORKSPACES);

    state.workspace_order = dedup_valid(std::mem::take(&mut state.workspace_order), valid_path);
    state.workspace_order.truncate(MAX_WORKSPACES);
    if state.workspace_order.len() <= 1 {
        state.workspace_order.clear();
    }

    cap_order_by_cwd(
        &mut state.order_by_cwd,
        &state.workspace_order,
        &state.recent_workspaces,
    );
    state
        .manual_order_cwds
        .retain(|cwd| state.order_by_cwd.contains_key(cwd));

    state.unread = dedup_valid(std::mem::take(&mut state.unread), valid_id);
    trim_keep_tail(&mut state.unread, MAX_UNREAD);

    state.todos = dedup_valid(std::mem::take(&mut state.todos), valid_id);
    trim_keep_tail(&mut state.todos, MAX_TODOS);

    let todo_set: HashSet<&str> = state.todos.iter().map(String::as_str).collect();
    state.todo_order_by_cwd.retain(|cwd, ids| {
        if !valid_path(cwd) {
            return false;
        }
        ids.retain(|id| todo_set.contains(id.as_str()));
        ids.len() > 1
    });
    cap_order_by_cwd(
        &mut state.todo_order_by_cwd,
        &state.workspace_order,
        &state.recent_workspaces,
    );
    state.todo_order_by_cwd.retain(|_, ids| ids.len() > 1);

    let protected: HashSet<&str> = state
        .todos
        .iter()
        .chain(state.unread.iter())
        .map(String::as_str)
        .collect();
    cap_dismissed_alerts(&mut state.dismissed_alerts, &protected);
}

/// 将单次增量补丁合并进内存状态并完成规整与上限裁剪。
pub fn apply_patch(state: &mut WebSessionMeta, patch: WebSessionMetaPatchParams) {
    for (manual, orders) in [
        (false, patch.set_order_by_cwd),
        (true, patch.set_manual_order_by_cwd),
    ] {
        for (cwd, ids) in orders {
            if !valid_path(&cwd) || (!manual && state.manual_order_cwds.contains(&cwd)) {
                continue;
            }
            let clean = dedup_valid(ids, valid_id);
            if clean.is_empty() {
                state.order_by_cwd.remove(&cwd);
            } else {
                if manual {
                    state.manual_order_cwds.insert(cwd.clone());
                }
                state.order_by_cwd.insert(cwd, clean);
            }
        }
    }

    for (cwd, ids) in patch.set_todo_order_by_cwd {
        if !valid_path(&cwd) {
            continue;
        }
        let clean = dedup_valid(ids, valid_id);
        if clean.len() <= 1 {
            state.todo_order_by_cwd.remove(&cwd);
        } else {
            state.todo_order_by_cwd.insert(cwd, clean);
        }
    }

    if !patch.add_recent_workspaces.is_empty() {
        let mut known: HashSet<String> = state.recent_workspaces.iter().cloned().collect();
        for cwd in patch.add_recent_workspaces {
            if valid_path(&cwd) && known.insert(cwd.clone()) {
                state.recent_workspaces.push(cwd);
            }
        }
    }

    if let Some(order) = patch.set_workspace_order {
        state.workspace_order = order;
    }

    for (id, flag) in patch.set_unread {
        if !valid_id(&id) {
            continue;
        }
        state.unread.retain(|item| item != &id);
        if flag {
            state.unread.push(id);
        }
    }

    for (id, flag) in patch.set_todos {
        if !valid_id(&id) {
            continue;
        }
        state.todos.retain(|item| item != &id);
        if flag {
            state.todos.push(id);
        }
    }

    for (id, incoming) in patch.merge_dismissed_alerts {
        if !valid_id(&id) {
            continue;
        }
        if let Some(merged) = merge_dismissed(state.dismissed_alerts.get(&id), incoming) {
            state.dismissed_alerts.insert(id, merged);
        }
    }

    for (id, mask) in patch.clear_dismissed_alerts {
        let Some(existing) = state.dismissed_alerts.get_mut(&id) else {
            continue;
        };
        if mask.outcome {
            existing.outcome = None;
            existing.outcome_kind = None;
            existing.outcome_at_ms = None;
        }
        if mask.swarm {
            existing.swarm = None;
        }
        if mask.plan {
            existing.plan = None;
        }
        if existing.outcome.is_none() && existing.swarm.is_none() && existing.plan.is_none() {
            state.dismissed_alerts.remove(&id);
        }
    }

    for id in patch.remove_sessions {
        remove_session_in_memory(state, &id);
    }

    if let Some(live_cwd_by_id) = patch.prune_live_cwd_by_id {
        state.order_by_cwd.retain(|cwd, ids| {
            ids.retain(|id| live_cwd_by_id.get(id).is_some_and(|live| live == cwd));
            !ids.is_empty()
        });
        state.todo_order_by_cwd.retain(|cwd, ids| {
            ids.retain(|id| live_cwd_by_id.get(id).is_some_and(|live| live == cwd));
            ids.len() > 1
        });
        state.unread.retain(|id| live_cwd_by_id.contains_key(id));
        state.todos.retain(|id| live_cwd_by_id.contains_key(id));
        state
            .dismissed_alerts
            .retain(|id, _| live_cwd_by_id.contains_key(id));

        if let Some(keep_workspaces) = patch.prune_keep_workspaces {
            let mut keep: HashSet<&str> = live_cwd_by_id.values().map(String::as_str).collect();
            for cwd in &keep_workspaces {
                if valid_path(cwd) {
                    keep.insert(cwd.as_str());
                }
            }
            state
                .recent_workspaces
                .retain(|cwd| keep.contains(cwd.as_str()));
            state
                .workspace_order
                .retain(|cwd| keep.contains(cwd.as_str()));
        }
    }

    normalize(state);
}

fn remove_session_in_memory(state: &mut WebSessionMeta, session_id: &str) {
    state.order_by_cwd.retain(|_, ids| {
        ids.retain(|item| item != session_id);
        !ids.is_empty()
    });
    state.todo_order_by_cwd.retain(|_, ids| {
        ids.retain(|item| item != session_id);
        ids.len() > 1
    });
    state.unread.retain(|item| item != session_id);
    state.todos.retain(|item| item != session_id);
    state.dismissed_alerts.remove(session_id);
}

/// 序列化为紧凑 JSON 并强制压在 `MAX_FILE_BYTES` 以内，彻底杜绝文件无限膨胀。
fn serialize_bounded(state: &mut WebSessionMeta) -> Result<String, CoreError> {
    normalize(state);
    for _ in 0..16 {
        let text = serde_json::to_string(state)
            .map_err(|error| CoreError::Config(format!("序列化 web-session-meta 失败：{error}")))?;
        if text.len() <= MAX_FILE_BYTES {
            return Ok(text);
        }
        // 超出字节上限时按可恢复程度逐级减半裁剪，直至落入预算内。
        if !state.order_by_cwd.is_empty() {
            let mut shrank = false;
            for ids in state.order_by_cwd.values_mut() {
                if ids.len() > 1 {
                    ids.truncate(ids.len() / 2);
                    shrank = true;
                }
            }
            if !shrank {
                let half = (state.order_by_cwd.len() / 2).max(1);
                let drop_keys: Vec<String> =
                    state.order_by_cwd.keys().take(half).cloned().collect();
                for key in drop_keys {
                    state.order_by_cwd.remove(&key);
                }
            }
        } else if !state.todo_order_by_cwd.is_empty() {
            state.todo_order_by_cwd.clear();
        } else if !state.dismissed_alerts.is_empty() {
            let half = (state.dismissed_alerts.len() / 2).max(1);
            let drop_keys: Vec<String> =
                state.dismissed_alerts.keys().take(half).cloned().collect();
            for key in drop_keys {
                state.dismissed_alerts.remove(&key);
            }
        } else if !state.recent_workspaces.is_empty() {
            let drop = (state.recent_workspaces.len() / 2).max(1);
            state.recent_workspaces.drain(..drop);
        } else if !state.workspace_order.is_empty() {
            let keep = state.workspace_order.len() / 2;
            state.workspace_order.truncate(keep);
        } else if !state.unread.is_empty() {
            let drop = (state.unread.len() / 2).max(1);
            state.unread.drain(..drop);
        } else if !state.todos.is_empty() {
            let drop = (state.todos.len() / 2).max(1);
            state.todos.drain(..drop);
        } else {
            break;
        }
        normalize(state);
    }
    serde_json::to_string(state)
        .map_err(|error| CoreError::Config(format!("序列化 web-session-meta 失败：{error}")))
}

fn read_disk(path: &Path) -> Result<(WebSessionMeta, String, bool), CoreError> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((WebSessionMeta::default(), String::new(), false));
        }
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take((MAX_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE_BYTES {
        tracing::warn!(
            path = %path.display(),
            limit = MAX_FILE_BYTES,
            "web-session-meta.json 超过大小上限，回退为空状态"
        );
        return Ok((WebSessionMeta::default(), String::new(), true));
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "web-session-meta.json UTF-8 损坏，回退为空状态");
            return Ok((WebSessionMeta::default(), String::new(), true));
        }
    };
    if text.trim().is_empty() {
        return Ok((WebSessionMeta::default(), text, true));
    }
    let mut state: WebSessionMeta = match serde_json::from_str(&text) {
        Ok(state) => state,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "web-session-meta.json 解析失败，回退为空状态");
            return Ok((WebSessionMeta::default(), String::new(), true));
        }
    };
    normalize(&mut state);
    Ok((state, text, true))
}

/// 读取状态文档；文件缺失时返回空状态且 `exists = false`，供前端执行一次性迁移。
pub fn load(home: &Path) -> Result<WebSessionMetaDocument, CoreError> {
    let path = home.join(FILE_NAME);
    let (state, text, exists) = read_disk(&path)?;
    Ok(WebSessionMetaDocument {
        revision: revision(&text),
        exists,
        state,
    })
}

/// 持独立文件锁合并增量补丁并原子写回，返回最新文档以及状态是否实际变化。
pub fn patch(
    home: &Path,
    params: WebSessionMetaPatchParams,
) -> Result<(WebSessionMetaDocument, bool), CoreError> {
    std::fs::create_dir_all(home)?;
    let path = home.join(FILE_NAME);
    let _guard = SessionLockGuard::acquire(home.join(LOCK_NAME), "web-session-meta")?;
    let (mut state, raw_text, existed) = read_disk(&path)?;
    let before = state.clone();
    apply_patch(&mut state, params);
    let changed = state != before;
    if existed && !changed {
        return Ok((
            WebSessionMetaDocument {
                revision: revision(&raw_text),
                exists: true,
                state,
            },
            false,
        ));
    }
    let serialized = serialize_bounded(&mut state)?;
    write_atomic(&path, &serialized)?;
    Ok((
        WebSessionMetaDocument {
            revision: revision(&serialized),
            exists: true,
            state,
        },
        changed,
    ))
}

/// 会话被删除时在 Core 侧立即清理对应记录；文件不存在或不含该会话时零磁盘写入。
pub fn remove_session(
    home: &Path,
    session_id: &str,
) -> Result<Option<WebSessionMetaDocument>, CoreError> {
    let path = home.join(FILE_NAME);
    if !path.exists() {
        return Ok(None);
    }
    let _guard = SessionLockGuard::acquire(home.join(LOCK_NAME), "web-session-meta")?;
    let (mut state, _, existed) = read_disk(&path)?;
    if !existed {
        return Ok(None);
    }
    let before = state.clone();
    remove_session_in_memory(&mut state, session_id);
    if state == before {
        return Ok(None);
    }
    let serialized = serialize_bounded(&mut state)?;
    write_atomic(&path, &serialized)?;
    Ok(Some(WebSessionMetaDocument {
        revision: revision(&serialized),
        exists: true,
        state,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use moc_protocol::WebDismissedAlertClearMask;

    #[test]
    fn only_explicit_order_survives_as_manual_until_reset_or_pruned() {
        let root = tempfile::tempdir().unwrap();
        let cwd = "/repo";
        let old = WebSessionMetaPatchParams {
            set_order_by_cwd: BTreeMap::from([(cwd.into(), vec!["a".into(), "b".into()])]),
            ..Default::default()
        };
        let (doc, _) = patch(root.path(), old.clone()).unwrap();
        assert!(doc.state.manual_order_cwds.is_empty());
        let manual = |ids| WebSessionMetaPatchParams {
            set_manual_order_by_cwd: BTreeMap::from([(cwd.into(), ids)]),
            ..Default::default()
        };
        patch(root.path(), manual(vec!["b".into(), "a".into()])).unwrap();
        let restored = load(root.path()).unwrap().state;
        assert!(restored.manual_order_cwds.contains(cwd));
        assert_eq!(restored.order_by_cwd[cwd], ["b", "a"]);
        assert!(!patch(root.path(), old).unwrap().1);

        let (doc, _) = patch(root.path(), manual(vec![])).unwrap();
        assert!(doc.state.manual_order_cwds.is_empty());
        assert!(doc.state.order_by_cwd.is_empty());
        patch(root.path(), manual(vec!["a".into(), "b".into()])).unwrap();
        remove_session(root.path(), "a").unwrap();
        remove_session(root.path(), "b").unwrap();
        let pruned = load(root.path()).unwrap().state;
        assert!(pruned.manual_order_cwds.is_empty());

        // Todo 手动顺序独立于 manual_order_cwds，仅保留存活 Todo，不足两条时自动清理。
        let (doc, _) = patch(
            root.path(),
            WebSessionMetaPatchParams {
                set_todos: BTreeMap::from([("t-1".into(), true), ("t-2".into(), true)]),
                set_todo_order_by_cwd: BTreeMap::from([(
                    cwd.into(),
                    vec!["t-2".into(), "t-1".into(), "not-a-todo".into()],
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(doc.state.manual_order_cwds.is_empty());
        assert_eq!(doc.state.todo_order_by_cwd[cwd], ["t-2", "t-1"]);

        let (doc, _) = patch(
            root.path(),
            WebSessionMetaPatchParams {
                set_todos: BTreeMap::from([("t-2".into(), false)]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(doc.state.todo_order_by_cwd.is_empty());
    }

    #[test]
    fn missing_file_loads_empty_and_patch_merges_independently() {
        let root = tempfile::tempdir().unwrap();
        let initial = load(root.path()).unwrap();
        assert!(!initial.exists);
        assert_eq!(initial.state, WebSessionMeta::default());

        // 维度 1：标记 Todo 与消隐蜂群暂停
        let (doc1, changed1) = patch(
            root.path(),
            WebSessionMetaPatchParams {
                set_todos: BTreeMap::from([("s-1".into(), true)]),
                merge_dismissed_alerts: BTreeMap::from([(
                    "s-1".into(),
                    WebDismissedAlerts {
                        swarm: Some("swarm:interrupted:1:paused".into()),
                        outcome: Some("outcome:failed:error:op-1".into()),
                        outcome_kind: Some("failed".into()),
                        outcome_at_ms: Some(100),
                        plan: None,
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(changed1);
        assert!(doc1.exists);
        assert_eq!(doc1.state.todos, vec!["s-1"]);
        // 旧版带 :paused 后缀的蜂群中断指纹自动归一化
        assert_eq!(
            doc1.state.dismissed_alerts["s-1"].swarm.as_deref(),
            Some("swarm:interrupted:1")
        );

        // 维度 2：并发增量合并 plan 维度，不影响已有 outcome / swarm 维度
        let (doc2, changed2) = patch(
            root.path(),
            WebSessionMetaPatchParams {
                merge_dismissed_alerts: BTreeMap::from([(
                    "s-1".into(),
                    WebDismissedAlerts {
                        plan: Some("plan:1".into()),
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(changed2);
        let dismissed = &doc2.state.dismissed_alerts["s-1"];
        assert_eq!(
            dismissed.outcome.as_deref(),
            Some("outcome:failed:error:op-1")
        );
        assert_eq!(dismissed.swarm.as_deref(), Some("swarm:interrupted:1"));
        assert_eq!(dismissed.plan.as_deref(), Some("plan:1"));

        // 重复相同补丁不产生变更也不改 revision
        let (doc_noop, changed_noop) = patch(
            root.path(),
            WebSessionMetaPatchParams {
                set_todos: BTreeMap::from([("s-1".into(), true)]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!changed_noop);
        assert_eq!(doc_noop.revision, doc2.revision);

        // 按维度清理仅清 swarm
        let (doc3, _) = patch(
            root.path(),
            WebSessionMetaPatchParams {
                clear_dismissed_alerts: BTreeMap::from([(
                    "s-1".into(),
                    WebDismissedAlertClearMask {
                        swarm: true,
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(doc3.state.dismissed_alerts["s-1"].swarm.is_none());
        assert_eq!(
            doc3.state.dismissed_alerts["s-1"].plan.as_deref(),
            Some("plan:1")
        );

        // 删除会话立即清空其全部条目
        let after_remove = remove_session(root.path(), "s-1")
            .unwrap()
            .expect("应检测到删除变更");
        assert!(after_remove.state.todos.is_empty());
        assert!(after_remove.state.dismissed_alerts.is_empty());
        assert!(remove_session(root.path(), "s-1").unwrap().is_none());
    }

    #[test]
    fn prune_and_hard_caps_prevent_unbounded_growth() {
        let root = tempfile::tempdir().unwrap();

        // 写入超量数据验证所有硬上限与文件字节上限
        let mut huge_order = BTreeMap::new();
        for w in 0..(MAX_WORKSPACES + 40) {
            let cwd = format!("/repo/ws-{w:04}");
            let ids: Vec<String> = (0..20).map(|i| format!("ses_{w:04}_{i:02}")).collect();
            huge_order.insert(cwd, ids);
        }
        let mut huge_dismissed = BTreeMap::new();
        for i in 0..(MAX_DISMISSED_ALERTS + 200) {
            huge_dismissed.insert(
                format!("ses_d_{i:05}"),
                WebDismissedAlerts {
                    outcome: Some(format!("outcome:failed:error:{i}")),
                    outcome_kind: Some("failed".into()),
                    outcome_at_ms: Some(i as u64),
                    swarm: None,
                    plan: None,
                },
            );
        }
        let huge_todos: Vec<String> = (0..(MAX_TODOS + 80))
            .map(|i| format!("ses_t_{i:04}"))
            .collect();
        let (doc, _) = patch(
            root.path(),
            WebSessionMetaPatchParams {
                set_order_by_cwd: huge_order,
                add_recent_workspaces: (0..(MAX_WORKSPACES + 40))
                    .map(|w| format!("/repo/ws-{w:04}"))
                    .collect(),
                set_todos: huge_todos.into_iter().map(|id| (id, true)).collect(),
                merge_dismissed_alerts: huge_dismissed,
                ..Default::default()
            },
        )
        .unwrap();

        assert!(doc.state.order_by_cwd.len() <= MAX_WORKSPACES);
        let total_ordered: usize = doc.state.order_by_cwd.values().map(Vec::len).sum();
        assert!(total_ordered <= MAX_TOTAL_ORDERED_SESSIONS);
        assert!(doc.state.recent_workspaces.len() <= MAX_WORKSPACES);
        assert_eq!(doc.state.todos.len(), MAX_TODOS);
        assert_eq!(doc.state.dismissed_alerts.len(), MAX_DISMISSED_ALERTS);
        // 淘汰最旧时间戳，保留最新记录
        assert!(!doc.state.dismissed_alerts.contains_key("ses_d_00000"));
        assert!(
            doc.state
                .dismissed_alerts
                .contains_key(&format!("ses_d_{:05}", MAX_DISMISSED_ALERTS + 199))
        );
        let file_len = std::fs::metadata(root.path().join(FILE_NAME))
            .unwrap()
            .len() as usize;
        assert!(file_len <= MAX_FILE_BYTES);

        // prune 按存活会话与保留工作区裁剪僵尸记录
        let (pruned, changed) = patch(
            root.path(),
            WebSessionMetaPatchParams {
                prune_live_cwd_by_id: Some(BTreeMap::from([(
                    "ses_t_0550".into(),
                    "/repo/ws-0295".into(),
                )])),
                prune_keep_workspaces: Some(vec!["/repo/manual-empty".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(changed);
        assert_eq!(pruned.state.todos, vec!["ses_t_0550"]);
        assert!(pruned.state.dismissed_alerts.is_empty());
        assert!(pruned.state.recent_workspaces.len() <= 2);
    }
}
