//! 分工、配模与启动都在同一根会话提交锁下完成。先整批校验，后创建子会话，最后发布简报。

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use moc_protocol::methods::{
    SessionEngine, SwarmBoard, SwarmChannel, SwarmKind, SwarmMember, SwarmPhase, SwarmStatus,
    SwarmSummary,
};
use serde::Deserialize;

use super::board::{active, matches, valid_name};
use super::journal::{Delivery, State, Tx};
use super::{COORDINATOR, MAIN, MemberRef, invalid, stale};
use crate::agents::{ToolPolicy, preset};
use crate::session::entries::{AgentSessionMeta, SessionOrigin};
use crate::{CoreError, ResolvedConfig};

pub(super) const MAX_BRIEF_BYTES: usize = 16_384;

#[derive(Deserialize)]
pub(super) struct Assignment {
    pub name: String,
    pub kind: SwarmKind,
    pub group: String,
    pub workspace: Option<super::workspace::Assignment>,
    #[serde(default)]
    pub writes: Vec<String>,
    #[serde(default)]
    pub dependencies: String,
    #[serde(default)]
    pub acceptance: String,
    pub task: Option<String>,
    pub tasks: Option<Vec<String>>,
    pub summary: Option<String>,
    pub summaries: Option<Vec<String>>,
    #[serde(default)]
    pub group_summary: Option<String>,
    pub n: Option<usize>,
    pub channels: Option<Vec<String>>,
    pub fork: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

fn member(name: String, kind: Option<SwarmKind>, model: String) -> SwarmMember {
    SwarmMember {
        name,
        kind,
        model,
        session_id: None,
        recruiter: String::new(),
        group: String::new(),
        workspace: None,
        task_title: None,
        brief: String::new(),
        writes: Vec::new(),
        dependencies: String::new(),
        acceptance: String::new(),
        fork: None,
        channels: Vec::new(),
        source: "coordinator".into(),
        next_model: None,
        proposed_model: None,
        status: SwarmStatus::Waiting,
        done: false,
        reason: None,
        suspended: false,
        queued: false,
        activity: None,
        last_post: None,
        steps: 0,
        tokens: 0,
        posts: 0,
        unread: 0,
        processed: 0,
        waiting_since: 0,
        mentions_only: true,
    }
}

impl State {
    pub fn new(root: &str, goal: String, model: String, limit: usize) -> Self {
        let mut lead = member(COORDINATOR.into(), None, model);
        lead.session_id = Some(root.into());
        lead.status = SwarmStatus::Working;
        let summary = SwarmSummary {
            root_id: root.into(),
            swarm_id: uuid::Uuid::new_v4().to_string(),
            title: goal.chars().take(72).collect(),
            revision: 0,
            version: 1,
            head: 0,
            phase: SwarmPhase::Planning,
            paused: false,
            automatic: false,
            pulse: Default::default(),
        };
        Self {
            view: SwarmBoard {
                summary,
                goal,
                goal_summary: None,
                group_summaries: BTreeMap::new(),
                members: vec![lead],
                channels: vec![SwarmChannel {
                    name: MAIN.into(),
                    archived: false,
                }],
                models: BTreeMap::new(),
                model_roles: Vec::new(),
                warnings: Vec::new(),
                decisions: Vec::new(),
                recent: Vec::new(),
                max_members: limit,
                error: None,
            },
            overrides: BTreeMap::new(),
            mail: BTreeMap::new(),
            ahead: BTreeMap::new(),
            delivering: BTreeMap::new(),
            watch: Default::default(),
            notified_failed_members: Default::default(),
            notified_failed_models: Default::default(),
            workspaces: Default::default(),
        }
    }

    /// 按「本群类型配置 → 全局/项目 `[swarm.models]` → 协调者主模型」推导成员默认模型，不含单人覆写。
    pub fn derived_model(
        &self,
        config: &ResolvedConfig,
        kind: SwarmKind,
    ) -> Result<(String, String), CoreError> {
        let coordinator = &self.member(COORDINATOR)?.model;
        let (selector, source) = [
            (self.view.models.get(kind.key()), "group"),
            (config.swarm.models.get(&kind), "settings"),
        ]
        .into_iter()
        .find_map(|(sel, src)| sel.filter(|s| *s != "inherit").map(|s| (s, src)))
        .unwrap_or((coordinator, "coordinator"));
        let model = match config.roles.swarm_role(selector)? {
            Some(_) if selector == "role:title" => config
                .resolve_title_model(coordinator)?
                .map(|model| model.selector)
                .ok_or_else(|| invalid(moc_i18n::t!("core.swarm.invalid_model")))?,
            Some("inherit") => resolve(config, coordinator)?,
            Some(target) => resolve(config, target)?,
            None => resolve(config, selector)?,
        };
        Ok((model, source.into()))
    }

    pub fn selected(
        &self,
        config: &ResolvedConfig,
        name: &str,
        kind: SwarmKind,
    ) -> Result<(String, String), CoreError> {
        if let Some(sel) = self.overrides.get(name) {
            if sel == COORDINATOR {
                return Ok((
                    self.member(COORDINATOR)?.model.clone(),
                    "coordinator".into(),
                ));
            }
            if sel != "inherit" {
                return Ok((resolve(config, sel)?, "member".into()));
            }
        }
        self.derived_model(config, kind)
    }

    pub fn set_kind_model(
        &mut self,
        config: &ResolvedConfig,
        kind: SwarmKind,
        model: &str,
    ) -> Result<(), CoreError> {
        if model == "inherit" {
            self.view.models.remove(kind.key());
        } else {
            let preference = if config.roles.swarm_role(model)?.is_some() {
                model.to_owned()
            } else {
                resolve(config, model)?
            };
            self.view.models.insert(kind.key().into(), preference);
        }
        self.refresh_draft(config)
    }

    pub fn refresh_draft(&mut self, config: &ResolvedConfig) -> Result<(), CoreError> {
        self.view.max_members = config.swarm.max_members;
        if self.count() > self.view.max_members {
            return Err(invalid("swarm.max_members exceeded"));
        }
        for i in 1..self.view.members.len() {
            let m = &self.view.members[i];
            if m.session_id.is_some() || !active(m) {
                continue;
            }
            let kind = m.kind.ok_or_else(stale)?;
            let (model, source) = self.selected(config, &m.name, kind)?;
            let m = &mut self.view.members[i];
            m.model = model;
            m.source = source;
        }
        Ok(())
    }

    pub(super) fn count(&self) -> usize {
        self.view
            .members
            .iter()
            .filter(|m| active(m) && m.kind.is_some_and(|k| !k.auxiliary()))
            .count()
    }

    #[cfg(test)]
    pub fn add(
        &mut self,
        actor: &str,
        a: Assignment,
        config: &ResolvedConfig,
    ) -> Result<(), CoreError> {
        self.add_with_user_models(actor, a, config, &HashSet::new())
            .map(|_| ())
    }

    /// 新增成员并执行模型门禁：凡指定模型不等于配置推导值，且未在用户最近一条直接消息的 `model://...` 中明确出现，
    /// 一律挂入 `proposed_model` 等待用户点击确认，绝不以未经授权的模型直接启动。
    /// 返回挂起等待模型确认的新成员名列表。
    pub fn add_with_user_models(
        &mut self,
        actor: &str,
        a: Assignment,
        config: &ResolvedConfig,
        explicit_user_models: &HashSet<String>,
    ) -> Result<Vec<String>, CoreError> {
        if self
            .member(actor)?
            .kind
            .is_some_and(preset::read_only_member)
            && !preset::read_only_member(a.kind)
        {
            return Err(invalid(
                "Read-only members may recruit only explore or review helpers. Ask the coordinator to assign other roles.",
            ));
        }
        let name = a.name.to_lowercase();
        if !valid_name(&name)
            || matches!(name.as_str(), "coordinator" | "all")
            || matches(&name, "monitor")
            || a.kind.auxiliary()
            || a.group.trim().is_empty()
        {
            return Err(invalid(
                "Provide a unique worker name, task kind and deliverable group.",
            ));
        }
        if a.kind == SwarmKind::Browser && !config.tools.browser.enabled {
            return Err(invalid("Browser tools are disabled."));
        }
        let count = match (&a.task, &a.tasks, a.n) {
            (Some(_), None, n) => n.unwrap_or(1),
            (None, Some(tasks), None) => tasks.len(),
            _ => return Err(invalid("Provide task with optional n, or tasks alone.")),
        };
        if count == 0 || count > config.swarm.max_members.saturating_sub(self.count()) {
            return Err(invalid("Batch exceeds swarm.max_members or is empty."));
        }
        let channels = match a.channels {
            Some(channels) => channels
                .into_iter()
                .map(|c| c.trim().to_lowercase())
                .collect(),
            None => self.member(actor)?.channels.clone(),
        };
        if channels.iter().any(|c| !self.channel_active(c)) {
            return Err(invalid("Create channels before assigning members."));
        }
        if let Some(source) = &a.fork
            && self.member(source)?.session_id.is_none()
        {
            return Err(invalid("Fork an existing member or coordinator only."));
        }
        let derived_selector = self.derived_model(config, a.kind)?.0;
        let (model_override, proposed_model) = match a.model.as_deref() {
            None => (None, None),
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(invalid("Model selector must not be empty."));
                }
                let (override_val, resolved_selector) =
                    if trimmed == "inherit" || trimmed == COORDINATOR {
                        let coord = resolve(config, &self.member(COORDINATOR)?.model)?;
                        (COORDINATOR.to_owned(), coord)
                    } else {
                        let sel = resolve(config, trimmed)?;
                        (sel.clone(), sel)
                    };
                if resolved_selector == derived_selector {
                    (None, None)
                } else if explicit_user_models.contains(&resolved_selector) {
                    (Some(override_val), None)
                } else {
                    (None, Some(resolved_selector))
                }
            }
        };
        let group = a.group.trim().to_owned();
        let dependencies = a.dependencies.trim().to_owned();
        let acceptance = a.acceptance.trim().to_owned();
        let writes: Vec<String> = a
            .writes
            .iter()
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect();
        let numbered = a.tasks.is_some() || a.n.is_some();
        let mut ids = Vec::with_capacity(count);
        for i in 0..count {
            let id = if numbered {
                format!("{name}-{}", i + 1)
            } else {
                name.clone()
            };
            if !valid_name(&id) || self.view.members.iter().any(|m| m.name == id) {
                return Err(invalid(format!("Invalid or previously used name: {id}")));
            }
            let brief = a
                .task
                .as_ref()
                .or_else(|| a.tasks.as_ref()?.get(i))
                .ok_or_else(stale)?
                .trim();
            if brief.is_empty() || brief.len() > MAX_BRIEF_BYTES {
                return Err(invalid(format!(
                    "Brief must be 1–{MAX_BRIEF_BYTES} UTF-8 bytes (got {} bytes).",
                    brief.len()
                )));
            }
            ids.push((id, brief));
        }
        let spaces = self.assign_spaces(actor, a.workspace, count, config, a.kind)?;
        let mut pending_confirm = Vec::new();
        for (i, (id, brief)) in ids.into_iter().enumerate() {
            let mut m = member(id.clone(), Some(a.kind), String::new());
            m.task_title = a
                .summaries
                .as_ref()
                .and_then(|list| list.get(i))
                .or(a.summary.as_ref())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(120).collect());
            m.brief = brief.to_owned();
            m.recruiter = actor.into();
            m.group = group.clone();
            m.workspace = spaces[i].clone();
            m.dependencies = dependencies.clone();
            m.writes = writes.clone();
            m.acceptance = acceptance.clone();
            m.channels = channels.clone();
            m.fork = a.fork.clone();
            if let Some(sel) = &model_override {
                self.overrides.insert(id.clone(), sel.clone());
            } else if let Some(proposal) = &proposed_model {
                m.proposed_model = Some(proposal.clone());
                pending_confirm.push(id);
            }
            self.view.members.push(m);
        }
        if let Some(line) = a
            .group_summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.view
                .group_summaries
                .insert(group, line.chars().take(160).collect());
        }
        self.recompute_warnings();
        self.refresh_draft(config)?;
        Ok(pending_confirm)
    }

    /// 仅基于当前仍未完工或正在运行的成员重算写入范围重叠告警：
    /// 已移除（Killed）、已停止/失败（Stopped）以及已完工且空闲（done 且未运行/未排队/未挂起）的成员不参与冲突检测。
    pub fn recompute_warnings(&mut self) {
        self.view.warnings.clear();
        let runnable: Vec<_> = self
            .view
            .members
            .iter()
            .filter(|m| {
                !m.writes.is_empty()
                    && (m.status == SwarmStatus::Working
                        || (m.status == SwarmStatus::Waiting
                            && (!m.done
                                || m.suspended
                                || m.queued
                                || self.mail.contains_key(&m.name))))
            })
            .collect();
        let mut seen = std::collections::BTreeSet::new();
        for (i, left) in runnable.iter().enumerate() {
            for right in &runnable[i + 1..] {
                for path in &right.writes {
                    let prefix = Path::new(path.split(['*', '?', '[']).next().unwrap_or_default());
                    if left.writes.iter().any(|p| {
                        let p = Path::new(p.split(['*', '?', '[']).next().unwrap_or_default());
                        p.starts_with(prefix) || prefix.starts_with(p)
                    }) && seen.insert((left.name.as_str(), right.name.as_str(), path.as_str()))
                    {
                        self.view
                            .warnings
                            .push(if left.workspace != right.workspace {
                                format!(
                                    "{} ↔ {}: {path} (isolated; check delivery conflicts)",
                                    left.name, right.name
                                )
                            } else {
                                format!("{} ↔ {}: {path}", left.name, right.name)
                            });
                    }
                }
            }
        }
    }

    /// 新增工蜂前检查名册中尚未被 `kill` 的失败/可恢复工蜂（排除刚加入的草稿）：
    /// 命中所有失败且可恢复成员（`Stopped + suspended + !done`），以及与新成员同组或写范围重叠的挂起成员，
    /// 仅返回当前调用方有权 `kill` 的名单，用于在 `add` 返回值里提醒协调者/招募者及时清理旧成员。
    pub(super) fn resumable_stopped_for_add(
        &self,
        actor: &str,
        group: &str,
        writes: &[String],
    ) -> Vec<String> {
        let group = group.trim();
        let writes: Vec<&str> = writes
            .iter()
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .collect();
        self.view
            .members
            .iter()
            .filter(|m| {
                active(m)
                    && m.session_id.is_some()
                    && m.kind.is_some_and(|k| !k.auxiliary())
                    && !m.done
                    && m.suspended
                    && (actor == COORDINATOR || m.recruiter == actor)
                    && (m.status == SwarmStatus::Stopped
                        || (!group.is_empty() && m.group.trim().eq_ignore_ascii_case(group))
                        || (!writes.is_empty()
                            && !m.writes.is_empty()
                            && writes.iter().any(|path| {
                                let prefix = Path::new(
                                    path.split(['*', '?', '[']).next().unwrap_or_default(),
                                );
                                m.writes.iter().any(|p| {
                                    let p = Path::new(
                                        p.split(['*', '?', '[']).next().unwrap_or_default(),
                                    );
                                    p.starts_with(prefix) || prefix.starts_with(p)
                                })
                            })))
            })
            .map(|m| m.name.clone())
            .collect()
    }

    pub fn auxiliary(
        &mut self,
        kind: SwarmKind,
        config: &ResolvedConfig,
    ) -> Result<String, CoreError> {
        debug_assert!(kind.auxiliary());
        if let Some(m) = self
            .view
            .members
            .iter()
            .find(|m| active(m) && m.kind == Some(kind))
        {
            return Ok(m.name.clone());
        }
        let n = self
            .view
            .members
            .iter()
            .filter(|m| m.kind == Some(kind))
            .count();
        let name = if n == 0 {
            kind.key().to_owned()
        } else {
            format!("{}-{}", kind.key(), n + 1)
        };
        let mut m = member(name.clone(), Some(kind), String::new());
        m.recruiter = COORDINATOR.into();
        m.mentions_only = true;
        m.brief =
            "Check the suspected stall. Inspect swarm status and the relevant board posts.".into();
        self.view.members.push(m);
        self.refresh_draft(config)?;
        Ok(name)
    }

    pub fn select(
        &mut self,
        config: &ResolvedConfig,
        name: &str,
        model: &str,
        user: bool,
    ) -> Result<(), CoreError> {
        self.select_with_auth(config, name, model, user, &HashSet::new())
            .map(|_| ())
    }

    /// 切换成员模型。非用户直接操作（`user == false`）时，无论是否跨供应商或是否开启审批：
    /// 只要目标模型与当前模型不同，仅当目标模型等于配置推导值（且未改写用户已定模型）
    /// 或在用户最近一条直接消息的 `model://...` 中明确出现时才放行，否则一律挂入 `proposed_model`。
    /// 返回 `Ok(true)` 表示已挂入 `proposed_model` 等待用户确认。
    pub fn select_with_auth(
        &mut self,
        config: &ResolvedConfig,
        name: &str,
        model: &str,
        user: bool,
        explicit_user_models: &HashSet<String>,
    ) -> Result<bool, CoreError> {
        let m = self.member(name)?;
        let kind = m
            .kind
            .ok_or_else(|| invalid("Change the coordinator through the session model picker."))?;
        let previous = m.model.clone();
        let (target_selector, override_value, source) = if model == "inherit" {
            let derived = self.derived_model(config, kind)?;
            (derived.0, None, derived.1)
        } else {
            let raw = if model == COORDINATOR {
                self.member(COORDINATOR)?.model.clone()
            } else {
                model.to_owned()
            };
            let selector = resolve(config, &raw)?;
            let override_value = if model == COORDINATOR {
                COORDINATOR.to_owned()
            } else {
                selector.clone()
            };
            let source = if model == COORDINATOR {
                "coordinator".into()
            } else {
                "member".into()
            };
            (selector, Some(override_value), source)
        };
        if target_selector == previous {
            if user {
                match override_value {
                    Some(ov) => {
                        self.overrides.insert(name.into(), ov);
                    }
                    None => {
                        self.overrides.remove(name);
                    }
                }
                let m = self.member_mut(name)?;
                m.source = source;
                m.next_model = None;
            }
            self.member_mut(name)?.proposed_model = None;
            return Ok(false);
        }
        let authorized = user || explicit_user_models.contains(&target_selector);
        if !authorized {
            self.member_mut(name)?.proposed_model = Some(target_selector);
            return Ok(true);
        }
        match override_value {
            Some(ov) => {
                self.overrides.insert(name.into(), ov);
            }
            None => {
                self.overrides.remove(name);
            }
        }
        let m = self.member_mut(name)?;
        m.proposed_model = None;
        m.source = source;
        if m.session_id.is_some() {
            m.next_model = Some(target_selector.clone());
        } else {
            m.model = target_selector.clone();
        }
        self.notified_failed_members.remove(name);
        self.notified_failed_models.remove(&target_selector);
        Ok(false)
    }

    /// 移除已校验的目标集合，返回待取消子会话 ID 与因招募者被移除而失去招募者、但仍存活的助手名单。
    fn kill_targets(
        &mut self,
        actor: &str,
        targets: Vec<String>,
    ) -> Result<(Vec<String>, Vec<String>), CoreError> {
        if targets.is_empty() {
            return Err(invalid("No matching active member."));
        }
        for target in &targets {
            self.allowed(actor, target, false)?;
        }
        let target_set: std::collections::HashSet<&str> =
            targets.iter().map(String::as_str).collect();
        let orphaned_helpers: Vec<String> = self
            .view
            .members
            .iter()
            .filter(|m| {
                active(m)
                    && m.kind.is_some()
                    && !target_set.contains(m.name.as_str())
                    && target_set.contains(m.recruiter.as_str())
            })
            .map(|m| m.name.clone())
            .collect();
        let mut ids = Vec::new();
        let mut removed_drafts = Vec::new();
        for target in &targets {
            let m = self.member_mut(target)?;
            if m.session_id.is_none() {
                // 未启动草稿尚未产生子会话与板子历史，直接移出名册以释放名称与名额。
                removed_drafts.push(target.clone());
                self.overrides.remove(target);
                self.ahead.remove(target);
            } else {
                m.status = SwarmStatus::Killed;
                m.suspended = false;
                ids.extend(m.session_id.clone());
            }
            self.mail.remove(target);
            self.delivering.remove(target);
        }
        if !removed_drafts.is_empty() {
            self.view
                .members
                .retain(|m| !removed_drafts.iter().any(|name| name == &m.name));
        }
        self.recompute_warnings();
        Ok((ids, orphaned_helpers))
    }

    pub fn kill_exact(&mut self, actor: &str, name: &str) -> Result<Vec<String>, CoreError> {
        let target = self
            .view
            .members
            .iter()
            .find(|m| active(m) && m.kind.is_some() && m.name == name)
            .map(|m| m.name.clone())
            .ok_or_else(|| invalid("No matching active member."))?;
        Ok(self.kill_targets(actor, vec![target])?.0)
    }

    /// 若名册中存在同名成员（无论是否已被移除），严格按精确名处理，避免已退役的 `deploy` 误杀 `deploy-2`；
    /// 仅在不存在同名成员时按分片前缀展开。
    pub fn kill_with_orphans(
        &mut self,
        actor: &str,
        name: &str,
    ) -> Result<(Vec<String>, Vec<String>), CoreError> {
        let targets: Vec<String> =
            if let Some(exact) = self.view.members.iter().find(|m| m.name == name) {
                if active(exact) && exact.kind.is_some() {
                    vec![exact.name.clone()]
                } else {
                    return Err(invalid("No matching active member."));
                }
            } else {
                self.view
                    .members
                    .iter()
                    .filter(|m| active(m) && m.kind.is_some() && matches(&m.name, name))
                    .map(|m| m.name.clone())
                    .collect()
            };
        self.kill_targets(actor, targets)
    }

    #[cfg(test)]
    pub fn kill(&mut self, actor: &str, name: &str) -> Result<Vec<String>, CoreError> {
        Ok(self.kill_with_orphans(actor, name)?.0)
    }
}

pub(super) fn resolve(config: &ResolvedConfig, selector: &str) -> Result<String, CoreError> {
    let resolved = config.resolve_model(selector)?;
    if resolved.fusion.is_some() || resolved.image_gen {
        return Err(invalid(moc_i18n::t!("core.swarm.invalid_model")));
    }
    Ok(resolved.selector)
}

fn append_brief_meta(out: &mut String, m: &SwarmMember, first_sep: &str) {
    let mut sep = first_sep;
    if let Some(task) = &m.workspace {
        out.push_str(sep);
        out.push_str(&format!("Isolated workspace: {task}. Work only here. Report changes; the coordinator handles delivery."));
        sep = "\n";
    }
    if !m.writes.is_empty() {
        out.push_str(sep);
        out.push_str("Write scope: ");
        out.push_str(&m.writes.join(", "));
        sep = "\n";
    }
    if !m.dependencies.is_empty() {
        out.push_str(sep);
        out.push_str("Dependencies: ");
        out.push_str(&m.dependencies);
        sep = "\n";
    }
    if !m.acceptance.is_empty() {
        out.push_str(sep);
        out.push_str("Acceptance: ");
        out.push_str(&m.acceptance);
    }
}

/// 公开贴到消息板上的成员简报：仅附带非空结构化尾段，不再输出 Rust Debug 数组或空占位。
pub(super) fn board_brief(m: &SwarmMember) -> String {
    if m.kind.is_some_and(SwarmKind::auxiliary) {
        return m.brief.clone();
    }
    let mut out = format!("@{} {}", m.name, m.brief.trim());
    append_brief_meta(&mut out, m, "\n");
    out
}

/// 投递给成员首轮的自然语言任务消息（对齐 Antigravity 首消息风格）。
pub(super) fn worker_brief(m: &SwarmMember) -> String {
    if m.kind.is_some_and(SwarmKind::auxiliary) {
        return m.brief.clone();
    }
    let recruiter = if m.recruiter.is_empty() {
        COORDINATOR
    } else {
        m.recruiter.as_str()
    };
    let mut out = format!(
        "You have just started. You are @{}. Brief from @{recruiter}:\n\n{}",
        m.name,
        m.brief.trim()
    );
    append_brief_meta(&mut out, m, "\n\n");
    out
}

impl Tx {
    pub async fn launch(&mut self, automatic: Option<bool>) -> Result<(), CoreError> {
        let parent = self.record.state.lock().await.metadata();
        let config = self.inner.project_config(Path::new(&parent.session.cwd))?;
        if parent.plan_active
            || self.inner.is_hibernating(&self.root)
            || self.inner.shutdown.is_cancelled()
        {
            return Err(stale());
        }
        if automatic.is_some()
            && (self.state.view.summary.phase != SwarmPhase::Pending || self.state.count() == 0)
        {
            return Err(stale());
        }
        self.state.member_mut(COORDINATOR)?.model = config
            .resolve_model(&parent.model)?
            .actual_selector()
            .into();
        if automatic.is_some() {
            let coordinator = self.state.member_mut(COORDINATOR)?;
            coordinator.suspended = false;
            if coordinator.status == SwarmStatus::Stopped {
                coordinator.status = SwarmStatus::Waiting;
            }
        }
        self.state.refresh_draft(&config)?;
        let mut batch = Vec::new();
        let mut prefixes = BTreeMap::new();
        for m in self
            .state
            .view
            .members
            .iter()
            .filter(|m| active(m) && m.session_id.is_none())
        {
            if let Some(name) = &m.workspace
                && !self.state.workspaces.get(name).is_some_and(|t| t.ready())
            {
                continue;
            }
            if m.proposed_model.is_some() {
                if automatic.is_some() {
                    return Err(invalid("A model change requires user confirmation."));
                }
                // 运行期增量启动时跳过待确认模型的成员，等待用户点击确认或拒绝后再拉起。
                continue;
            }
            if m.kind == Some(SwarmKind::Browser) && !config.tools.browser.enabled {
                return Err(invalid("Browser tools are disabled."));
            }
            let fork = m
                .fork
                .as_ref()
                .map(|source| {
                    self.state
                        .member(source)?
                        .session_id
                        .clone()
                        .ok_or_else(stale)
                })
                .transpose()?;
            if let Some(channel) = m.channels.first()
                && !self.state.channel_active(channel)
            {
                return Err(invalid("Choose an active channel for the brief."));
            }
            if let Some(id) = &fork
                && !prefixes.contains_key(id)
            {
                let source = self.inner.sessions.get(id).await?;
                let mut prefix = {
                    let state = source.state.lock().await;
                    crate::compact::replay::model_messages(&state, None, None)
                };
                let mut pending = std::collections::HashSet::new();
                let mut complete = 0;
                for (i, message) in prefix.iter().enumerate() {
                    pending.extend(message.tool_calls().map(|c| c.id.as_str()));
                    for result in message.tool_results() {
                        pending.remove(result.tool_call_id.as_str());
                    }
                    if pending.is_empty() {
                        complete = i + 1;
                    }
                }
                prefix.truncate(complete);
                prefix.retain(|m| m.role != moc_llm::Role::System);
                prefixes.insert(id.clone(), prefix);
            }
            batch.push((m.clone(), fork));
        }
        let caps = self.store.live.as_ref().ok_or_else(stale)?.clone();
        for (m, source) in &batch {
            let kind = m.kind.ok_or_else(stale)?;
            let mut meta = AgentSessionMeta {
                preset: Some(format!("swarm-{}", kind.key())),
                read_only: preset::read_only_member(kind),
                swarm: Some(MemberRef {
                    swarm_id: self.state.view.summary.swarm_id.clone(),
                    name: m.name.clone(),
                    workspace: m.workspace.clone(),
                    kind: Some(kind),
                }),
                ..Default::default()
            };
            let mut engine = parent.engine;
            if m.workspace.is_some() {
                engine = SessionEngine::Standard;
                meta.tool_policy = Some(ToolPolicy::Allow(
                    [
                        "read", "grep", "find", "edit", "write", "bash", "execute", "todo",
                    ]
                    .into_iter()
                    .chain(super::tools::NAMES)
                    .map(str::to_owned)
                    .collect(),
                ));
            }
            if kind == SwarmKind::Browser {
                engine = SessionEngine::Standard;
                let mut policy = self
                    .inner
                    .agent_presets
                    .get(preset::BROWSER_ROLE)
                    .expect("浏览器角色已注册")
                    .tools
                    .clone();
                if let ToolPolicy::Allow(tools) = &mut policy {
                    tools.extend(super::tools::NAMES.map(str::to_owned));
                }
                meta.tool_policy = Some(policy);
            }
            let child = self
                .inner
                .sessions
                .create(
                    &parent.session.cwd,
                    &m.model,
                    engine,
                    parent.permission,
                    Some(&m.name),
                    SessionOrigin::spawned(
                        &self.root,
                        parent.session.delegation_depth + 1,
                        Some(meta),
                    ),
                    config.session.compress,
                )
                .await?;
            self.staged.ids.push(child.id.clone());
            if let Some(name) = &m.workspace {
                let task = &self.state.workspaces.get(name).ok_or_else(stale)?.binding;
                let row = task.load(&config.home)?;
                crate::worktree::swarm::boundary(&config, &row, preset::read_only_member(kind))?;
            }
            let record = self.inner.sessions.get(&child.id).await?;
            self.inner
                .sessions
                .ensure_write_lease(&child.id, &record, &caps.frontend)
                .await?;
            self.inner
                .sessions
                .ensure_transcript_header(&record)
                .await?;
            if let Some(id) = source {
                for message in &prefixes[id] {
                    self.inner
                        .sessions
                        .append_message(&child.id, message.clone(), None, None)
                        .await?;
                }
            }
            self.state.member_mut(&m.name)?.session_id = Some(child.id);
        }
        for (m, _) in &batch {
            if !m.kind.is_some_and(SwarmKind::auxiliary) {
                self.post(
                    &m.recruiter,
                    m.channels.first().map(String::as_str),
                    board_brief(m),
                    None,
                    true,
                )?;
            }
        }
        let head = self.state.view.summary.head;
        for (m, _) in &batch {
            let target = self.state.member_mut(&m.name)?;
            if !m.kind.is_some_and(SwarmKind::auxiliary) {
                target.processed = head;
                target.waiting_since = head;
                target.unread = 0;
            } else {
                target.unread = self
                    .store
                    .posts
                    .iter()
                    .filter(|p| !p.message.control)
                    .count() as u64;
            }
            self.state.mail.insert(m.name.clone(), Delivery::Brief);
        }
        if automatic.is_none()
            && batch
                .iter()
                .any(|(m, _)| m.kind.is_some_and(|k| !k.auxiliary()))
        {
            self.state.view.summary.phase = SwarmPhase::Running;
            self.state.watch = Default::default();
        }
        if let Some(automatic) = automatic {
            self.state.view.summary.automatic = automatic;
            self.state.view.summary.phase = SwarmPhase::Running;
            self.store.submitted_by = None;
            self.state.view.error = None;
        }
        self.state.view.summary.version += 1;
        Ok(())
    }
}
