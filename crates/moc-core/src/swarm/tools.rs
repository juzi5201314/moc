//! 原生与 PTC 共用的工具。参数面按身份裁剪；执行时再读取已提交身份，拒绝跨分支或迟到调用。

use std::collections::HashSet;

use futures_util::future::BoxFuture;
use moc_llm::ToolDef;
use moc_protocol::methods::{SwarmKind, SwarmMessagesParams, SwarmPhase};
use serde_json::{Value, json};

use super::journal::Tx;
use super::{COORDINATOR, Role, invalid, stale};
use crate::CoreError;
use crate::tools::{Tier, Tool, ToolCtx, ToolError, ToolOutcome};

pub(crate) const NAMES: [&str; 4] = ["swarm", "post_message", "read_board", "swarm_wait"];
pub(crate) struct BoardTool(pub &'static str);

impl Role {
    fn actions(self) -> &'static [&'static str] {
        match self {
            Self::Coordinator(SwarmPhase::Planning) => &[
                "status", "models", "title", "add", "kill", "submit", "channel",
            ],
            Self::Coordinator(SwarmPhase::Pending) | Self::Member(SwarmKind::Monitor) => {
                &["status", "models"]
            }
            Self::Coordinator(_) => &[
                "status", "models", "title", "add", "model", "kill", "resume", "channel",
                "deliver", "commit",
            ],
            Self::Member(_) => &["status", "models", "add", "model", "kill", "channel"],
        }
    }

    pub(crate) fn define(self, def: &mut ToolDef) {
        let actions = self.actions();
        def.parameters["properties"]["action"]["enum"] = json!(actions);
        if let Self::Member(kind) = self
            && crate::agents::preset::read_only_member(kind)
        {
            def.parameters["properties"]["kind"]["enum"] = json!(["explore", "review"]);
        }
        if !actions.contains(&"add") {
            def.description = Some("Read this swarm's roster and board status. Use only the actions listed for your role.".into());
        }
        if let Some(properties) = def.parameters["properties"].as_object_mut() {
            properties.retain(|name, _| match name.as_str() {
                "action" | "offset" | "limit" => true,
                "name" => actions.contains(&"add"),
                "channel" | "op" => actions.contains(&"channel"),
                "title" => actions.contains(&"title"),
                "model" => actions.contains(&"add") || actions.contains(&"model"),
                "group_summaries" => actions.contains(&"title"),
                "summary" => actions.contains(&"title") || actions.contains(&"add"),
                "workspace" => actions.contains(&"add") && matches!(self, Self::Coordinator(_)),
                "workspaces" | "checks" => actions.contains(&"deliver"),
                "files" | "message" => actions.contains(&"commit"),
                _ => actions.contains(&"add"),
            });
            if !actions.contains(&"title")
                && let Some(summary) = properties.get_mut("summary")
            {
                summary["description"] =
                    json!("Concise task title (4-10 words) shown in Overview and Members.");
            }
        }
    }
}

impl Tool for BoardTool {
    fn name(&self) -> &'static str {
        self.0
    }
    fn description(&self) -> &'static str {
        match self.0 {
            "swarm_worktree" => {
                "Manage retained task worktrees of this root session only. List ids, assign a focused follow-up, or explicitly deliver verified changes or request a branch commit. Never discard files or restart a swarm."
            }
            "swarm" => {
                "Manage this swarm. add creates a worker for an independent parallel slice or an unblocked distinct domain, kind, or role (do not pre-add workers blocked on earlier steps, and do not repurpose finished workers for unrelated domains/kinds); pass name, kind, group, task (or tasks), crisp summary/summaries, owned paths in writes, and omit model unless the user explicitly requested a model:// selector (any non-default model not explicitly given as model:// in the user's latest message is held for user confirmation). title updates title, summary, and optional group_summaries. submit ends planning for user or kernel approval when available. status inspects members (kind, done, writes) and slots (used/max); models lists selectors; kill retires looping or finished members to free slots while keeping history; model proposes or applies a user-requested model change (never use it to work around upstream failures); resume is for explicit user recovery requests (kernel handles automatic retries); channel manages channels."
            }
            "post_message" => {
                "Post to the board for same-role follow-ups, handoffs, and decisions. Address @name, @group, @#channel or @all; cite #seq inline."
            }
            "read_board" => {
                "Read visible posts since your processed cursor. Follow more before waiting."
            }
            _ => {
                "Sleep silently until a relevant post arrives (background job completions also wake you); ends this turn immediately. Skip when replying to the user—ending your turn already parks you. Returns immediately if relevant unread posts exist. Never poll."
            }
        }
    }
    fn tier(&self) -> Tier {
        Tier::Read
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> ToolDef {
        let str_prop = |desc: &str| json!({"type":"string","description":desc});
        let strs_prop =
            |desc: &str| json!({"type":"array","items":{"type":"string"},"description":desc});
        let num_prop = |desc: &str| json!({"type":"integer","minimum":0,"description":desc});
        let bool_prop = |desc: &str| json!({"type":"boolean","description":desc});
        let (properties, required) = match self.0 {
            "swarm_worktree" => (
                json!({
                    "action":{"type":"string","enum":["list","assign","deliver","commit"]},
                    "id":str_prop("Exact worktree id from list."),"task":str_prop("Follow-up instructions for assign."),
                    "checks":strs_prop("Acceptance commands for deliver."),"files":strs_prop("Exact paths for commit."),"message":str_prop("Commit message.")
                }),
                vec!["action"],
            ),
            "swarm" => (
                json!({
                    "action": str_prop("Swarm action to perform."),
                    "offset": num_prop("Pagination offset for action=status."),
                    "limit": num_prop("Page size for action=status."),
                    "title": str_prop("Short goal-oriented swarm title (4-8 words) for action=title."),
                    "summary": str_prop("For title: one-line goal summary (<=12 words). For add: concise task title (4-10 words) shown in Overview and Members."),
                    "summaries": strs_prop("Per-shard concise task titles (4-10 words each) matching tasks on add."),
                    "group_summary": str_prop("Optional one-line thread goal (<=12 words) for this member's group on add."),
                    "group_summaries": {
                        "type": "object",
                        "additionalProperties": {"type": "string"},
                        "description": "Optional map of group name to one-line thread goal (<=12 words) for action=title."
                    },
                    "name": str_prop("Lowercase job name for add (e.g. parser, verifier), or target member for model/kill/resume/channel."),
                    "kind": {
                        "type": "string",
                        "enum": ["explore", "execute", "review", "verify", "docs", "browser"],
                        "description": "Worker role preset for add (resolves default model and read-only policy)."
                    },
                    "task": str_prop("Self-contained natural-language brief (<=16384 UTF-8 bytes): goal, needed pointers (paths/#seq), and done-criteria. Do not prefix with the member name or file-scope disclaimers."),
                    "tasks": strs_prop("Per-worker shard briefs (<name>-1..k, each <=16384 UTF-8 bytes); mutually exclusive with task/n."),
                    "n": num_prop("Homogeneous worker count (<name>-1..n) sharing task; mutually exclusive with tasks."),
                    "group": str_prop("Deliverable-oriented thread name for Overview grouping (not an agent name)."),
                    "writes": strs_prop("Optional workspace paths owned by this worker (omit or empty for read-only roles)."),
                    "workspaces": strs_prop("For deliver: distinct development task ids. Wait for all selected members to finish first. Verified changes return unstaged; selected members retire."),
                    "checks": strs_prop("For deliver: required acceptance commands. Run on the exact merged copy, not on the source."),
                    "files": strs_prop("For commit: exact changed relative paths on one independent task branch. Set name to its workspace id. Requires user confirmation."),
                    "message": str_prop("Commit message for the independent branch. Never pushes or merges."),
                    "workspace": {"type":"object", "additionalProperties":false,
                        "description":"Coordinator only. Omit to share (helpers inherit). Use new with a unique task id for one isolated tree, also shared by a batch; each creates id-1, id-2, ...; join reuses an existing id. Omit base for uncommitted batch delivery; set base to HEAD, a local ref or full SHA for an independent branch.",
                        "properties":{"mode":{"type":"string","enum":["shared","new","each","join"]},"id":{"type":"string"},"base":{"type":"string"}},"required":["mode"]},
                    "dependencies": str_prop("Optional ordering dependency on a member or #seq (omit when none)."),
                    "acceptance": str_prop("Optional acceptance check when not already clear in task (omit when redundant)."),
                    "channels": strs_prop("Optional non-main channels to subscribe on add (array of names; first is home channel; do not use `channel`)."),
                    "fork": str_prop("Optional existing member name (or coordinator) whose conversation history to copy."),
                    "model": str_prop("Exact model selector from action=models (strip any model:// prefix), or 'inherit'/'coordinator'. Omit on add to follow preferences. Any model that differs from config preferences or the member's current model is applied directly ONLY when explicitly present as model://... in the user's latest direct message; otherwise it is held in proposed_model for explicit user confirmation. Never switch models to work around upstream errors."),
                    "channel": str_prop("Non-main channel name for action=channel."),
                    "op": {
                        "type": "string",
                        "enum": ["list", "create", "subscribe", "unsubscribe", "archive"],
                        "description": "Channel operation for action=channel."
                    }
                }),
                vec!["action"],
            ),
            "post_message" => (
                json!({
                    "text": str_prop("Concise natural-language post. Address @name, @group, @#channel or @all; lead with [done]/[review]/[risk]/[blocked]/[user] when applicable."),
                    "channel": str_prop("Optional target channel (defaults to your home channel or main)."),
                    "screenshot": str_prop("Optional image artifact URI from your own session (artifact://artifacts/... or artifact://browser/...).")
                }),
                vec!["text"],
            ),
            "read_board" => (
                json!({
                    "since": num_prop("Read posts strictly after this sequence number (defaults to your processed cursor)."),
                    "limit": num_prop("Maximum posts or members to return."),
                    "seq": num_prop("Fetch one specific post by sequence number."),
                    "channel": str_prop("Read explicit history of one channel."),
                    "all": bool_prop("Read explicit history across all visible channels from the start."),
                    "members": bool_prop("Return paginated roster status instead of posts."),
                    "offset": num_prop("Roster pagination offset when members=true.")
                }),
                vec![],
            ),
            _ => (
                json!({
                    "since": num_prop("Highest sequence number you have actually read (never the board head if unread posts remain)."),
                    "mentions_only": bool_prop("Wake only on @name, @group, @#channel, or @all (default true; unread posts are still kept). Pass false when watching all visible posts between decisions or waiting on an unaddressed peer update; read unread posts before switching back to true.")
                }),
                vec![],
            ),
        };
        ToolDef::new(
            self.0,
            json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            invoke(ctx, self.0, args).await.map_err(|e| {
                ToolError::new(
                    "E_SWARM",
                    match e {
                        CoreError::Session(text) | CoreError::Config(text) => text,
                        e => e.to_string(),
                    },
                )
            })
        })
    }
}

fn output(value: Value, end: bool) -> ToolOutcome {
    let text = value.to_string();
    let mut result = if end {
        ToolOutcome::end_prompt(text)
    } else {
        ToolOutcome::success(text)
    };
    result.structured_content = Some(value);
    result
}

fn serialized_len(msg: &moc_protocol::methods::SwarmMessage, buf: &mut Vec<u8>) -> usize {
    buf.clear();
    serde_json::to_writer(&mut *buf, msg).map_or(usize::MAX, |()| buf.len() + 1)
}

fn truncate_message_to_budget(
    msg: &mut moc_protocol::methods::SwarmMessage,
    orig_bytes: usize,
    budget: usize,
) {
    let original = std::mem::take(&mut msg.text);
    let notice = format!("\n\n[truncated: original {orig_bytes} bytes]");
    let mut buf = Vec::new();
    msg.text.clone_from(&notice);
    if serialized_len(msg, &mut buf) > budget {
        msg.text = format!("[truncated: original {orig_bytes} bytes]");
        return;
    }
    let mut lo = 0usize;
    let mut hi = original.len();
    let mut best = 0usize;
    while lo <= hi {
        let mut mid = lo + (hi - lo) / 2;
        while mid > 0 && !original.is_char_boundary(mid) {
            mid -= 1;
        }
        msg.text.clear();
        msg.text.push_str(&original[..mid]);
        msg.text.push_str(&notice);
        if serialized_len(msg, &mut buf) <= budget {
            best = mid;
            if mid == original.len() {
                break;
            }
            let mut next = mid + 1;
            while next < original.len() && !original.is_char_boundary(next) {
                next += 1;
            }
            lo = next;
        } else if mid == 0 {
            break;
        } else {
            hi = mid - 1;
        }
    }
    msg.text.clear();
    msg.text.push_str(&original[..best]);
    msg.text.push_str(&notice);
}

pub(super) fn parse_assignment(args: &Value) -> Result<super::roster::Assignment, CoreError> {
    if args.get("channel").is_some_and(|v| !v.is_null()) {
        return Err(invalid(
            "Use `channels` (array of channel names) on add, not `channel`.",
        ));
    }
    serde_json::from_value(args.clone()).map_err(|e| invalid(e.to_string()))
}

pub(super) async fn screenshot(
    paths: &crate::session::store::SessionPaths,
    uri: &str,
) -> Result<std::path::PathBuf, CoreError> {
    let (dir, name) = if let Some(name) = uri.strip_prefix("artifact://artifacts/") {
        (paths.artifacts(), name)
    } else if let Some(name) = uri.strip_prefix("artifact://browser/") {
        (paths.browser(), name)
    } else {
        return Err(invalid("Expected a session screenshot artifact URI."));
    };
    if !crate::resources::is_valid_artifact_filename(name)
        || !matches!(
            name.rsplit('.').next(),
            Some("png" | "jpg" | "jpeg" | "webp" | "gif")
        )
        || !tokio::fs::symlink_metadata(&dir).await?.is_dir()
        || !tokio::fs::symlink_metadata(dir.join(name)).await?.is_file()
    {
        return Err(invalid("Invalid screenshot artifact."));
    }
    Ok(dir.join(name))
}

/// 从根会话 transcript 提取触发当前轮次的最近一条真实用户输入；
/// 若最近一轮是 `swarm_wake` / `agent` / `goal_round` 自动唤醒，则返回 `None`。
fn latest_direct_user_text(state: &crate::session::state::SessionState) -> Option<String> {
    let entry = state.transcript.iter().rev().find(|entry| {
        entry.message.role == moc_llm::Role::User
            && entry.reminder.is_none()
            && entry.job_notice.is_none()
            && entry.bash.is_none()
            && entry.agent_result.is_none()
    })?;
    if entry.swarm_wake.is_some() || entry.agent.is_some() || entry.goal_round.is_some() {
        return None;
    }
    Some(entry.message.text())
}

/// 从用户原话中提取全部显式 `model://<selector>` 令牌并按当前配置解析为规范选择器集合。
pub(super) fn extract_explicit_user_models(
    text: &str,
    config: &crate::ResolvedConfig,
) -> HashSet<String> {
    let mut out = HashSet::new();
    let mut rest = text;
    let mut offset = 0usize;
    while let Some(pos) = rest.find("model://") {
        let abs = offset + pos;
        let preceded_by_ident = text[..abs]
            .chars()
            .next_back()
            .is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '_' | '-' | '.'));
        let after = &rest[pos + "model://".len()..];
        if !preceded_by_ident {
            let end = after
                .find(|ch: char| {
                    ch.is_whitespace()
                        || matches!(
                            ch,
                            '(' | ')'
                                | '['
                                | ']'
                                | '{'
                                | '}'
                                | '<'
                                | '>'
                                | '"'
                                | '\''
                                | '`'
                                | ','
                                | ';'
                                | '!'
                                | '?'
                                | '。'
                                | '，'
                                | '；'
                                | '、'
                                | '（'
                                | '）'
                                | '【'
                                | '】'
                                | '！'
                                | '？'
                                | '“'
                                | '”'
                                | '‘'
                                | '’'
                        )
                })
                .unwrap_or(after.len());
            let token = after[..end].trim_end_matches(['.', ':']);
            if !token.is_empty()
                && let Ok(selector) = super::roster::resolve(config, token)
            {
                out.insert(selector);
            }
        }
        let advance = pos + "model://".len();
        rest = &rest[advance..];
        offset += advance;
    }
    out
}

async fn invoke(ctx: &ToolCtx, tool: &str, args: Value) -> Result<ToolOutcome, CoreError> {
    if tool == "swarm_worktree" {
        let result = moc_shared::task::spawn_result(crate::worktree::swarm::leftover::run(
            ctx.clone(),
            args,
        ))
        .await
        .map_err(|e| invalid(e.to_string()))??;
        return Ok(output(result, false));
    }
    let (root, group, actor) = {
        let state = ctx.state.lock().await;
        if let Some(m) = state.swarm_member() {
            (
                state.session.parent_session_id.clone().ok_or_else(stale)?,
                m.swarm_id.clone(),
                m.name.clone(),
            )
        } else {
            (
                ctx.session_id.clone(),
                state
                    .swarm
                    .as_ref()
                    .ok_or_else(stale)?
                    .summary
                    .swarm_id
                    .clone(),
                COORDINATOR.into(),
            )
        }
    };
    let mut tx = Tx::open(&ctx.core, &root).await?;
    let phase = tx.state.view.summary.phase;
    let m = tx.state.member(&actor)?;
    let processed = m.processed;
    let role = m.kind.map_or(Role::Coordinator(phase), Role::Member);
    if tx.state.view.summary.swarm_id != group
        || phase == SwarmPhase::Off
        || tx.state.view.summary.paused
        || m.session_id.as_ref() != Some(&ctx.session_id)
        || !role.permits(tool)
        || !super::supported(&ctx.op.capabilities.frontend)
        || ctx.cancel.is_cancelled()
        || tx.store.live.is_none()
        || ctx.core.is_hibernating(&root)
    {
        return Err(stale());
    }
    let string = |key: &str| {
        args[key]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| invalid(format!("Missing {key}.")))
    };
    let action = args["action"].as_str().unwrap_or("");
    let name = args["name"].as_str().unwrap_or(&actor).to_lowercase();
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let limit = (args["limit"].as_u64().unwrap_or(32) as usize).clamp(1, 200);
    let since = args["since"].as_u64();
    if tool == "swarm" && !role.actions().contains(&action) {
        return Err(invalid("Action unavailable for this role or phase."));
    }
    let mut budget = crate::tools::output::budget(&ctx.config.tools.output);
    if ctx.nested {
        // PTC 同时返回 JSON 文本和结构化值。文本再次转义至多翻倍，另留结果信封空间。
        budget = budget.min(ctx.config.tools.ptc.max_result_bytes.saturating_sub(256) / 3);
    }
    let mut stop = Vec::new();
    let mut end = false;
    let cacheable =
        !matches!(tool, "read_board" | "swarm_wait") && !matches!(action, "status" | "models");
    if cacheable && tx.duplicate(format!("{}:{}", ctx.session_id, ctx.tool_call_id)) {
        return Ok(output(json!({"committed":true}), action == "submit"));
    }
    if tool == "swarm" && action == "commit" {
        let files = serde_json::from_value::<Vec<String>>(args["files"].clone())
            .map_err(|_| invalid("Provide exact file paths."))?;
        let result = super::delivery::commit(
            tx,
            ctx,
            string("name")?,
            &files,
            string("message")?.to_owned(),
        )
        .await?;
        return Ok(output(result, false));
    }
    if tool == "swarm" && action == "deliver" {
        let strings = |field: &str| {
            serde_json::from_value::<Vec<String>>(args[field].clone())
                .map_err(|_| invalid(format!("Provide {field} as an array of strings.")))
        };
        let delivery =
            super::delivery::deliver(tx, ctx.clone(), strings("workspaces")?, strings("checks")?);
        let result = moc_shared::task::spawn_result(delivery)
            .await
            .map_err(|e| invalid(e.to_string()))??;
        return Ok(output(result, false));
    }
    let value = match tool {
        "read_board" if args["members"] == true => {
            return Ok(output(tx.status(offset, limit), false));
        }
        "read_board" => {
            let channel = args["channel"].as_str().map(str::to_lowercase);
            let explicit = args["all"] == true || channel.is_some();
            let mut q = SwarmMessagesParams {
                since: Some(since.unwrap_or(if explicit { 0 } else { processed })),
                seq: args["seq"].as_u64(),
                channel,
                limit: Some(limit),
                ..Default::default()
            };
            let msg_budget = budget.saturating_sub(512);
            let mut page = tx.messages(&q, (!explicit).then_some(actor.as_str()), msg_budget);
            let mut truncated = false;
            if page.messages.is_empty() && page.more {
                // 单条帖子超出当前输出预算（例如 PTC 折算或 JSON 转义膨胀）时，截断正文并推进游标，避免永久死锁。
                q.limit = Some(1);
                let single = tx.messages(&q, (!explicit).then_some(actor.as_str()), usize::MAX);
                if let Some(mut msg) = single.messages.into_iter().next() {
                    let orig_bytes = msg.text.len();
                    truncate_message_to_budget(&mut msg, orig_bytes, msg_budget);
                    page.messages.push(msg);
                    page.more = single.more;
                    truncated = true;
                } else {
                    return Err(invalid(
                        "Next post exceeds the current output budget; it remains unread.",
                    ));
                }
            }
            tx.mark_read(&actor, &page.messages)?;
            let mut result = json!({"messages":page.messages,"more":page.more,"head":page.summary.head,
                "processed":tx.state.member(&actor)?.processed, "unread":tx.state.member(&actor)?.unread});
            if truncated {
                result["truncated"] = json!(true);
            }
            if !truncated && result.to_string().len() > budget {
                return Err(invalid("Reduce the page limit."));
            }
            result
        }
        "swarm_wait" => {
            if let Some(seq) = tx.wait(&actor, since, args["mentions_only"] != false)? {
                return Ok(output(
                    json!({"unread":seq,"read_with":"read_board"}),
                    false,
                ));
            }
            end = true;
            json!({"waiting_since":tx.state.view.summary.head})
        }
        "post_message" => {
            let shot = args["screenshot"].as_str().map(str::to_owned);
            if role == Role::Member(SwarmKind::Monitor) && shot.is_some() {
                return Err(invalid("Monitor posts may only cite board entries."));
            }
            if let Some(uri) = &shot {
                screenshot(&ctx.paths, uri).await?;
            }
            let text = string("text")?;
            if text.len() > (budget / 2).min(16_384) {
                return Err(invalid("Split this post into shorter messages."));
            }
            let pending_workers = if actor == COORDINATOR && text.trim_start().starts_with("[done]")
            {
                if !crate::tools::acceptance::ready(&*ctx.state.lock().await, false) {
                    return Err(invalid("Complete plan_check first."));
                }
                tx.state.still_active_workers()
            } else {
                Vec::new()
            };
            let seq = tx.post(&actor, args["channel"].as_str(), text.into(), shot, false)?;
            let recipients = tx
                .posts
                .last()
                .map(|p| p.message.recipients.clone())
                .unwrap_or_default();
            let unavailable: Vec<String> = recipients
                .iter()
                .filter_map(|name| {
                    let m = tx.state.member(name).ok()?;
                    if m.kind.is_some_and(|k| !k.auxiliary())
                        && (m.status == moc_protocol::methods::SwarmStatus::Stopped || m.suspended)
                    {
                        let state = if m.status == moc_protocol::methods::SwarmStatus::Stopped {
                            "stopped"
                        } else {
                            "suspended"
                        };
                        Some(format!("{name} ({state})"))
                    } else {
                        None
                    }
                })
                .collect();
            let mut result = json!({"seq": seq, "recipients": recipients});
            if !unavailable.is_empty() {
                result["unavailable"] = json!(unavailable);
            }
            if tx.state.view.summary.phase == SwarmPhase::Complete && !pending_workers.is_empty() {
                result["still_active"] = json!(pending_workers);
            }
            result
        }
        _ => match action {
            "status" => return Ok(output(tx.status(offset, limit), false)),
            "models" => {
                return Ok(output(
                    json!({"models":ctx.config.available_models().into_iter().filter(|m| m.fusion.is_none() && !m.image_gen).map(|m| m.selector).collect::<Vec<_>>(), "preferences":ctx.config.swarm.models}),
                    false,
                ));
            }
            "title" => {
                tx.state.view.summary.title = string("title")?.chars().take(128).collect();
                if let Some(line) = args["summary"].as_str().map(str::trim) {
                    tx.state.view.goal_summary = (!line.is_empty())
                        .then(|| line.chars().take(160).collect());
                }
                if let Some(map) = args["group_summaries"].as_object() {
                    for (group, val) in map {
                        let key = group.trim();
                        if key.is_empty() {
                            continue;
                        }
                        if let Some(line) = val.as_str().map(str::trim) {
                            if line.is_empty() {
                                tx.state.view.group_summaries.remove(key);
                            } else {
                                tx.state
                                    .view
                                    .group_summaries
                                    .insert(key.to_owned(), line.chars().take(160).collect());
                            }
                        }
                    }
                }
                tx.state.view.summary.version += 1;
                json!({
                    "title": tx.state.view.summary.title,
                    "summary": tx.state.view.goal_summary,
                    "group_summaries": tx.state.view.group_summaries,
                })
            }
            "add" => {
                let a = parse_assignment(&args)?;
                let explicit_user_models = if actor == COORDINATOR && ctx.user_initiated {
                    let state = tx.record.state.lock().await;
                    latest_direct_user_text(&state)
                        .map(|text| extract_explicit_user_models(&text, &ctx.config))
                        .unwrap_or_default()
                } else {
                    HashSet::new()
                };
                let resumable_stopped = if phase == SwarmPhase::Planning {
                    Vec::new()
                } else {
                    tx.state
                        .resumable_stopped_for_add(&actor, &a.group, &a.writes)
                };
                let pending_confirm =
                    tx.state
                        .add_with_user_models(&actor, a, &ctx.config, &explicit_user_models)?;
                if phase == SwarmPhase::Planning {
                    tx.state.view.summary.version += 1;
                } else {
                    tx.launch(None).await?;
                }
                let mut status = tx.status(offset, limit);
                let mut hints = Vec::new();
                if !pending_confirm.is_empty() {
                    status["pending_model_confirmation"] = json!(pending_confirm);
                    hints.push(format!(
                        "Requested non-default model for ({}) was not explicitly specified via model:// in the user's latest message; parked in proposed_model awaiting user confirmation before launch.",
                        pending_confirm.join(", ")
                    ));
                }
                if !resumable_stopped.is_empty() {
                    status["resumable_stopped"] = json!(resumable_stopped);
                    hints.push(format!(
                        "Failed/suspended worker(s) ({}) remain active and resumable; call swarm(action=\"kill\", name=...) for any replaced worker to prevent accidental resume and workspace conflicts.",
                        resumable_stopped.join(", ")
                    ));
                }
                if !hints.is_empty() {
                    status["hint"] = json!(hints.join(" "));
                }
                status
            }
            "submit" => {
                if tx.state.view.members.len() < 2 {
                    return Err(invalid("Draft the first assignments before submitting."));
                }
                if tx.state.view.members.iter().any(|m| {
                    super::board::active(m)
                        && m.session_id.is_none()
                        && m.kind == Some(SwarmKind::Browser)
                }) && !ctx.config.tools.browser.enabled
                {
                    return Err(invalid("Browser tools are disabled."));
                }
                tx.state.view.summary.phase = SwarmPhase::Pending;
                tx.state.view.summary.version += 1;
                tx.store.submitted_by = Some(ctx.op.operation_id.clone());
                end = true;
                json!({"submitted":tx.state.view.summary.version})
            }
            "channel" => {
                let op = string("op")?;
                if op == "list" {
                    return Ok(output(json!(tx.state.view.channels), false));
                }
                tx.channel(&actor, op, &string("channel")?.to_lowercase(), &name)?;
                tx.state.view.summary.version += 1;
                json!(tx.state.view.channels)
            }
            "kill" => {
                let (ids, orphaned_helpers) = tx.state.kill_with_orphans(&actor, &name)?;
                for id in &ids {
                    tx.store.recovering.remove(id);
                }
                stop = ids;
                tx.state.view.summary.version += 1;
                tx.control_post(&actor, format!("kill {name}"));
                if orphaned_helpers.is_empty() {
                    json!({"removed": name})
                } else {
                    json!({"removed": name, "orphaned_helpers": orphaned_helpers})
                }
            }
            "resume" => {
                let target = args["name"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_lowercase);
                let resumed = tx
                    .resume_members(target.as_deref(), ctx.user_initiated)
                    .await?;
                tx.state.view.summary.version += 1;
                tx.control_post(&actor, format!("resume {}", resumed.join(", ")));
                json!({"resumed": resumed})
            }
            "model" => {
                tx.state.allowed(&actor, &name, true)?;
                let explicit_user_models = if actor == COORDINATOR && ctx.user_initiated {
                    let state = tx.record.state.lock().await;
                    latest_direct_user_text(&state)
                        .map(|text| extract_explicit_user_models(&text, &ctx.config))
                        .unwrap_or_default()
                } else {
                    HashSet::new()
                };
                let proposed = tx.state.select_with_auth(
                    &ctx.config,
                    &name,
                    string("model")?,
                    false,
                    &explicit_user_models,
                )?;
                if !proposed {
                    tx.switch_idle(&name).await?;
                }
                tx.state.view.summary.version += 1;
                let mut member = json!(tx.state.member(&name)?);
                if proposed {
                    member["pending_model_confirmation"] = json!(true);
                    member["hint"] = json!(
                        "Model change was not explicitly specified via model:// in the user's latest message; parked in proposed_model for explicit user confirmation. Do not switch models to work around errors."
                    );
                }
                member
            }
            _ => return Err(stale()),
        },
    };
    tx.commit().await?;
    super::scheduler::retire_sessions(&ctx.core, &root, &stop).await;
    Ok(output(value, end))
}
