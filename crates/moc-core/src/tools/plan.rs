//! plan 仅起草；edit 按行修订，exit_plan 提交。已提交版本始终冻结。

use futures_util::future::BoxFuture;
use moc_llm::ToolDef;
use moc_protocol::{PlanInfo, PlanStatus, SessionUpdate};
use serde::Deserialize;
use serde_json::Value;

use super::edit::{error_outcome, redirect_output};
use super::{Tier, Tool, ToolCtx, ToolError, ToolOutcome, schema};
use crate::hashline::apply::{
    EditError, EditOutput, EditRequest, commit_plan, diff_windows, encode_file, plan_edit,
};
use crate::session::entries::EntryPayload;

/// 单个计划文件的字节上限。
const MAX_PLAN_BYTES: usize = 512 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanArgs {
    title: String,
    markdown: String,
    #[serde(default)]
    resolved_decisions: Vec<crate::grill::ResolvedDecisionInput>,
}

fn parse_plan_args(args: Value) -> Result<PlanArgs, ToolError> {
    serde_path_to_error::deserialize(args).map_err(|error| {
        ToolError::new(
            "E_BAD_PAYLOAD",
            format!("{error}. Use edit on the current local:// plan for revisions."),
        )
    })
}

pub struct PlanTool;

impl Tool for PlanTool {
    fn name(&self) -> &'static str {
        "plan"
    }

    fn description(&self) -> &'static str {
        "Create one draft. End with exactly one ## Acceptance or ## 验收 section. Every nonblank line there must be '- [ ] step ⇒ expected' (optional [post-delivery] before step for external checks only). Include all required checks. Revise via edit on local://, submit via exit_plan."
    }

    fn tier(&self) -> Tier {
        Tier::Read
    }

    fn parallel_safe(&self) -> bool {
        false
    }

    fn def(&self) -> ToolDef {
        ToolDef::new(
            "plan",
            schema(
                serde_json::json!({
                "research":{"type":"string","description":"For multi-agent planning only: call plan with just research (scope and directions) before drafting. Repeat after decisions change."},
                    "title": {"type":"string"},
                    "markdown": {"type":"string","description":"Initial plan text only. Never rewrite an existing plan here."},
                    "resolved_decisions": {
                        "type": "array",
                        "description": "Optional 1-2 word condensed labels for prior custom freeform answers in this interview, keyed by previous question id.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": {"type": "string"},
                                "value": {"type": "string", "description": "1-2 word short label"}
                            },
                            "required": ["id", "value"],
                            "additionalProperties": false
                        }
                    },
                }),
                &[],
            ),
        )
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            if args.as_object().is_some_and(|x| x.len() == 1)
                && let Some(scope) = args["research"].as_str()
            {
                return crate::agents::planning::research(ctx, scope).await;
            }
            let args = parse_plan_args(args)?;
            let saved = write_draft(ctx, args.title, args.markdown).await?;
            if !args.resolved_decisions.is_empty() {
                let updated = {
                    let state = ctx.state.lock().await;
                    if state.plan_active {
                        let mut next = state.grill_decisions.clone();
                        crate::grill::apply_resolved_decisions(&mut next, &args.resolved_decisions)
                            .then_some(next)
                    } else {
                        None
                    }
                };
                if let Some(decisions) = updated {
                    if let Err(error) = ctx
                        .sessions
                        .set_grill_decisions(&ctx.session_id, decisions.clone())
                        .await
                    {
                        tracing::warn!(session_id = %ctx.session_id, %error, "写入 grill 决策回填失败");
                    } else {
                        ctx.op
                            .emit(SessionUpdate::GrillDecisionsUpdated { decisions });
                    }
                }
            }
            Ok(saved)
        })
    }
}

/// 原生与 execute 子调用都需要把计划变更和审查快照一起落盘。
pub(crate) fn review_call(name: &str, arguments: &str) -> bool {
    matches!(name, "plan" | "exit_plan")
        || (name == "edit"
            && serde_json::from_str::<Value>(arguments).is_ok_and(|args| is_plan_edit(name, &args)))
}

pub(crate) fn is_plan_edit(name: &str, args: &Value) -> bool {
    name == "edit"
        && args["path"]
            .as_str()
            .is_some_and(|path| path.starts_with("local://"))
}

/// 和工具成功结果一起提交。重启时不读取可能尚未提交的工作副本。
pub(crate) async fn review_commit(
    ctx: &ToolCtx,
    call: &moc_llm::ToolCall,
) -> Result<Option<crate::session::entries::TurnCommit>, crate::CoreError> {
    use crate::session::stored::StoredEntry;
    let state = ctx.state.lock().await;
    let Some(turn) = &state.review_turn else {
        return Ok(None);
    };
    let missing = || {
        crate::CoreError::Session(moc_i18n::t!("core.err.review_evidence_revision").into_owned())
    };
    let handoff = state
        .review
        .as_ref()
        .and_then(|cp| cp.handoff.as_ref())
        .ok_or_else(missing)?;
    let assistant = StoredEntry::tool_owner(&state.entries).ok_or_else(missing)?;
    if assistant
        .message
        .tool_calls()
        .filter(|c| c.id == call.id && c.name == call.name)
        .count()
        != 1
    {
        return Err(missing());
    }
    Ok(Some(crate::session::entries::TurnCommit::ReviewTool {
        handoff: handoff.id.clone(),
        assistant: assistant.id.clone(),
        call: call.id.clone(),
        snapshot: Box::new(turn.clone()),
    }))
}
async fn save_draft(ctx: &ToolCtx, plan: &PlanInfo) -> Result<(), ToolError> {
    // 自动修订在 exit_plan 前只写独立工作文件，取消时不污染用户的计划列表。
    if let Some(turn) = ctx.state.lock().await.review_turn.as_mut() {
        turn.draft = Some(plan.clone());
        return Ok(());
    }
    ctx.sessions
        .append(&ctx.session_id, EntryPayload::plan(plan, PlanStatus::Draft))
        .await
        .map_err(|error| ToolError::new("E_PLAN_WRITE", error.to_string()))?;
    Ok(())
}

fn working_draft(state: &crate::session::state::SessionState) -> Option<&PlanInfo> {
    match &state.review_turn {
        Some(turn) => turn.draft.as_ref(),
        None => state
            .plans
            .iter()
            .rev()
            .find(|plan| plan.status == PlanStatus::Draft),
    }
}

async fn write_draft(
    ctx: &ToolCtx,
    title: String,
    markdown: String,
) -> Result<ToolOutcome, ToolError> {
    if markdown.trim().is_empty() {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "plan markdown must not be empty",
        ));
    }
    if markdown.len() > MAX_PLAN_BYTES {
        return Err(ToolError::new("E_PLAN_TOO_LARGE", "plan exceeds 512 KiB"));
    }
    let title = title.trim().to_owned();
    if title.is_empty() {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "plan title must not be empty",
        ));
    }
    {
        let state = ctx.state.lock().await;
        if let Some(active) = edit_target(&state) {
            return Err(ToolError::new(
                "E_PLAN_EXISTS",
                format!(
                    "A plan already exists at {}. Read it and use edit for targeted changes, not plan.",
                    active.path
                ),
            ));
        }
    }
    let plan_id = crate::ids::plan_id();
    let path = ctx.paths.plans().join(format!("{plan_id}.md"));
    tokio::fs::create_dir_all(ctx.paths.plans())
        .await
        .map_err(|error| ToolError::new("E_PLAN_WRITE", error.to_string()))?;
    tokio::fs::write(&path, &markdown)
        .await
        .map_err(|error| ToolError::new("E_PLAN_WRITE", error.to_string()))?;
    let path_text = format!("local://{plan_id}.md");
    let plan = PlanInfo {
        plan_id: plan_id.clone(),
        title,
        path: path_text.clone(),
        markdown,
        status: PlanStatus::Draft,
        version: 0,
        previous_plan_id: None,
        annotations: Vec::new(),
    };
    save_draft(ctx, &plan).await?;
    Ok(ToolOutcome::success(format!(
        "Plan {plan_id} saved at {path_text}. Use read and edit for any changes, or call exit_plan to submit."
    )))
}

fn edit_target(state: &crate::session::state::SessionState) -> Option<&PlanInfo> {
    working_draft(state).or_else(|| {
        let status = if state.review_turn.is_some() {
            PlanStatus::Submitted
        } else {
            PlanStatus::Revised
        };
        state.plans.iter().rev().find(|p| p.status == status)
    })
}

pub(super) async fn apply_edits(
    ctx: &ToolCtx,
    mut request: EditRequest,
    payload: String,
) -> Result<ToolOutcome, ToolError> {
    if ctx.mode != crate::service::mode::Mode::Plan || ctx.subagent || request.move_lines.is_some()
    {
        return Err(ToolError::new(
            "E_MODE",
            "Only the planner may edit the current plan. Moves are not allowed.",
        ));
    }
    if request.edits.is_empty() {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "edits must contain at least one item.",
        ));
    }
    let base = {
        let state = ctx.state.lock().await;
        match edit_target(&state) {
            Some(active) if active.path == request.path => active.clone(),
            Some(active) => {
                return Err(ToolError::new(
                    "E_PLAN_TARGET",
                    format!("Read and edit the current plan at {}.", active.path),
                ));
            }
            None if state
                .plans
                .iter()
                .any(|p| p.path == request.path && p.status == PlanStatus::Submitted) =>
            {
                return Err(ToolError::new(
                    "E_PLAN_UNDER_REVIEW",
                    "This plan is under review; wait for review notes.",
                ));
            }
            None => {
                return Err(ToolError::new(
                    "E_PLAN_NOT_FOUND",
                    "No editable plan; create a draft with plan first.",
                ));
            }
        }
    };
    let base_path = std::fs::canonicalize(ctx.paths.plans().join(format!("{}.md", base.plan_id)))
        .map_err(|error| ToolError::new("E_PLAN_READ", error.to_string()))?;
    let served = ctx.anchors.served(&base_path).unwrap_or_default();
    request.path = base_path.to_string_lossy().into_owned();
    let max_bytes = ctx
        .config
        .tools
        .output
        .max_file_bytes
        .min(MAX_PLAN_BYTES as u64);
    let edit_plan = match plan_edit(
        &ctx.cwd,
        &request,
        &served,
        None,
        ctx.config.tools.edit.max_edits,
        max_bytes,
    ) {
        Ok(plan) => plan,
        Err(EditError::Tool(content)) => {
            return Ok(error_outcome(
                ctx,
                &request,
                &base_path,
                None,
                Some(&base.path),
                content,
            ));
        }
        Err(error) => return Err(ToolError::new("E_PLAN_READ", error.to_string())),
    };
    observe_noop(ctx, payload, !edit_plan.no_changes)?;
    if edit_plan.no_changes {
        return Ok(ToolOutcome::success("No changes made."));
    }
    let bytes = encode_file(&edit_plan.snapshot, &edit_plan.lines);
    let markdown = String::from_utf8_lossy(&bytes);
    if markdown.len() > MAX_PLAN_BYTES {
        return Err(ToolError::new("E_PLAN_TOO_LARGE", "plan exceeds 512 KiB"));
    }
    if markdown.trim().is_empty() {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "plan markdown must not be empty",
        ));
    }
    if base.status == PlanStatus::Draft {
        let output = commit_plan(edit_plan, &ctx.anchors, max_bytes)
            .await
            .map_err(|error| ToolError::new("E_PLAN_WRITE", error.to_string()))?;
        let mut plan = base;
        plan.markdown = markdown.into_owned();
        save_draft(ctx, &plan).await?;
        return Ok(saved_draft(ctx, output, &base_path, &base_path, &plan));
    }
    let plan_id = crate::ids::plan_id();
    let path = ctx.paths.plans().join(format!("{plan_id}.md"));
    tokio::fs::create_dir_all(ctx.paths.plans())
        .await
        .map_err(|error| ToolError::new("E_PLAN_WRITE", error.to_string()))?;
    tokio::fs::write(&path, &bytes)
        .await
        .map_err(|error| ToolError::new("E_PLAN_WRITE", error.to_string()))?;
    // 新草稿建立独立快照：只授权新 diff 显示的行，不继承冻结底版的旧 tag。
    let metadata = tokio::fs::metadata(&path)
        .await
        .map_err(|error| ToolError::new("E_PLAN_READ", error.to_string()))?;
    let epoch = crate::hashline::SnapshotId::from_metadata_and_bytes(&metadata, &bytes);
    ctx.anchors.record_page(
        crate::tools::normalized(&path),
        epoch,
        edit_plan.lines.len(),
        || crate::hashline::content_hash(&edit_plan.lines),
        &diff_windows(&edit_plan.diff.files[0].hunks),
        None,
    );
    let plan = PlanInfo {
        plan_id: plan_id.clone(),
        title: base.title,
        path: format!("local://{plan_id}.md"),
        markdown: markdown.into_owned(),
        status: PlanStatus::Draft,
        version: 0,
        // 新草稿是底版的直接后继：提交时 plan_diff 对照的就是这个被评审版本。
        previous_plan_id: Some(base.plan_id),
        annotations: Vec::new(),
    };
    save_draft(ctx, &plan).await?;
    Ok(saved_draft(
        ctx,
        EditOutput {
            content: edit_plan.output,
            diff: Some(edit_plan.diff),
        },
        &base_path,
        &crate::tools::normalized(&path),
        &plan,
    ))
}

/// 与 `edit` 一致的复读防护：同一批编辑反复打不出变化时让模型停下重读。
fn observe_noop(ctx: &ToolCtx, payload: String, changed: bool) -> Result<(), ToolError> {
    let count = ctx.anchors.observe_edit(payload, changed);
    if count >= ctx.config.tools.edit.noop_loop_threshold {
        return Err(ToolError::new(
            "E_NOOP_LOOP",
            "The same edit produced no change repeatedly; re-check the target content",
        ));
    }
    Ok(())
}

fn saved_draft(
    ctx: &ToolCtx,
    mut output: EditOutput,
    base_path: &std::path::Path,
    draft_path: &std::path::Path,
    plan: &PlanInfo,
) -> ToolOutcome {
    redirect_output(&mut output, base_path, &plan.path);
    super::edit::track_diff(ctx, &output, &[draft_path]);
    let mut outcome = ToolOutcome::success(format!(
        "{}\n\nPlan draft {} saved at {}. Use this URI for further edits or reads, or call exit_plan to submit.",
        output.content, plan.plan_id, plan.path
    ));
    outcome.diff = output.diff;
    outcome
}

pub struct ExitPlanTool;

// Web 的历史回放以 exit_plan 成功结果重建计划卡片。
fn submitted_message(plan: &PlanInfo) -> String {
    format!(
        "Plan {} (v{}) is ready for review at {}.",
        plan.plan_id, plan.version, plan.path
    )
}

impl Tool for ExitPlanTool {
    fn name(&self) -> &'static str {
        "exit_plan"
    }

    fn description(&self) -> &'static str {
        "Submit the saved plan and end this prompt. Only for a provably impossible goal itself, supply impossible instead of a plan. Difficulty, missing access and conflicting constraints do not qualify. Use response only during an automated revision."
    }

    fn tier(&self) -> Tier {
        Tier::Read
    }

    fn parallel_safe(&self) -> bool {
        false
    }

    fn def(&self) -> ToolDef {
        ToolDef::new(
            "exit_plan",
            schema(
                serde_json::json!({
                "recommended_execution_strategy":{"enum":["normal","boost","swarm","turbo"],"description":"Required on every new or changed version. Choose independently of drafting: normal for short tasks, boost for sequential refinement, swarm for parallel work, turbo for competing testable implementations. Never mention this recommendation in prose."},
                    "response": {"type":"string","description":"Address each finding by ID with changes or counterevidence."},
                    "evidence":{"type":"array","description":"Automatic revisions only. One answer per pending check. Give a source locator, probe steps, plan change or failed attempts in method and the result or missing input in result. External requires an attempted alternative.","items":{
                        "type":"object","additionalProperties":false,"required":["id","kind","method","result"],
                        "properties":{"id":{"type":"string"},"kind":{"enum":["source","probe","change","external"]},"method":{"type":"string"},"result":{"type":"string"},"alternative":{"type":"string"}}
                    }},
                    "impossible": crate::agents::plan_review::impossible_schema()
                }),
                &[],
            ),
        )
    }

    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct ExitPlanArgs {
                recommended_execution_strategy: Option<moc_protocol::PlanStrategy>,
                response: Option<String>,
                evidence: Option<Vec<moc_protocol::PlanEvidence>>,
                impossible: Option<moc_protocol::PlanImpossibility>,
            }
            let args: ExitPlanArgs = serde_json::from_value(args)
                .map_err(|error| ToolError::new("E_BAD_PAYLOAD", error.to_string()))?;
            if ctx.mode != crate::service::mode::Mode::Plan || ctx.subagent {
                return Err(ToolError::new(
                    "E_MODE",
                    "Only the planner can submit a plan.",
                ));
            }
            if args
                .impossible
                .as_ref()
                .is_some_and(|claim| !crate::agents::plan_review::valid_claim(claim))
            {
                return Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    "Provide a goal, proof and alternatives.",
                ));
            }
            if args.impossible.is_some() && args.recommended_execution_strategy.is_some() {
                return Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    "Do not recommend execution for an impossibility claim",
                ));
            }
            let mut state = ctx.state.lock().await;
            if let Some(turn) = &state.review_turn {
                if args.impossible.is_none() {
                    let changed = turn.draft.as_ref().is_some_and(|draft| {
                        state
                            .plans
                            .iter()
                            .rev()
                            .find(|p| p.status == PlanStatus::Submitted)
                            .is_none_or(|p| p.markdown != draft.markdown || p.title != draft.title)
                    });
                    crate::service::prompt::review::validate_evidence(
                        &state,
                        args.evidence.as_deref().unwrap_or_default(),
                        changed,
                    )
                    .map_err(|message| ToolError::new("E_BAD_PAYLOAD", message))?;
                } else if args.evidence.is_some() {
                    return Err(ToolError::new(
                        "E_BAD_PAYLOAD",
                        "Submit an independent proof without evidence replies.",
                    ));
                }
            }
            let contract = state
                .review_turn
                .as_ref()
                .and_then(|t| t.draft.as_ref())
                .filter(|d| {
                    args.impossible.is_none()
                        && state
                            .plans
                            .iter()
                            .rev()
                            .find(|x| x.status == PlanStatus::Submitted)
                            .is_none_or(|p| p.markdown != d.markdown || p.title != d.title)
                })
                .map(|d| {
                    crate::service::contract::freeze(&state, d, args.recommended_execution_strategy)
                })
                .transpose()
                .map_err(|s| ToolError::new("E_BAD_PAYLOAD", s))?;
            let crate::session::state::SessionState {
                review_turn, plans, ..
            } = &mut *state;
            if let Some(turn) = review_turn.as_mut() {
                if args.impossible.is_none()
                    && args.response.as_deref().is_none_or(|s| s.trim().is_empty())
                {
                    return Err(ToolError::new(
                        "E_BAD_PAYLOAD",
                        "Supply a response with the revision.",
                    ));
                }
                turn.response = args.response;
                turn.evidence = args.evidence.unwrap_or_default();
                turn.impossible = args.impossible;
                if turn.impossible.is_none()
                    && let Some(draft) = turn.draft.as_mut()
                {
                    let current = plans
                        .iter()
                        .rev()
                        .find(|p| p.status == PlanStatus::Submitted);
                    if current
                        .is_none_or(|p| p.markdown != draft.markdown || p.title != draft.title)
                    {
                        draft.version = plans
                            .iter()
                            .map(|p| p.version)
                            .max()
                            .unwrap_or_default()
                            .saturating_add(1);
                        draft.previous_plan_id = current.map(|p| p.plan_id.clone());
                        draft.status = PlanStatus::Submitted;
                        turn.contract = contract.map(|mut c| {
                            c.version = draft.version;
                            c
                        });
                        return Ok(ToolOutcome::end_prompt(submitted_message(draft)));
                    }
                }
                return Ok(ToolOutcome::end_prompt(
                    "Revision submitted for verification.",
                ));
            }
            drop(state);
            if args.response.is_some() || args.evidence.is_some() {
                return Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    "No revision is in progress.",
                ));
            }
            if let Some(claim) = args.impossible {
                let id = ctx
                    .state
                    .lock()
                    .await
                    .plans
                    .iter()
                    .rev()
                    .find(|p| p.status == PlanStatus::Submitted)
                    .map(|p| p.plan_id.clone());
                crate::service::prompt::review::begin(
                    &ctx.sessions,
                    &ctx.op,
                    id,
                    None,
                    Some(claim),
                    None,
                )
                .await
                .map_err(|e| ToolError::new("E_PLAN_WRITE", e.to_string()))?;
                return Ok(ToolOutcome::end_prompt(
                    "Impossibility claim submitted for independent verification.",
                ));
            }
            let (plan, previous, version) = {
                let state = ctx.state.lock().await;
                let plans = &state.plans;
                let plan = plans
                    .iter()
                    .rev()
                    .find(|plan| plan.status == PlanStatus::Draft)
                    // 重复调用 exit_plan 时把刚提交的那一版再发一次，行为幂等。
                    .or_else(|| {
                        plans
                            .iter()
                            .rev()
                            .find(|plan| plan.status == PlanStatus::Submitted)
                    })
                    .cloned()
                    .ok_or_else(|| {
                        ToolError::new("E_PLAN_NOT_FOUND", "no saved plan is available")
                    })?;
                let is_draft = plan.status == PlanStatus::Draft;
                let previous = if is_draft {
                    plans
                        .iter()
                        .rev()
                        .find(|other| {
                            other.status == PlanStatus::Revised && other.plan_id != plan.plan_id
                        })
                        .cloned()
                } else {
                    None
                };
                let version = if is_draft {
                    // 审阅版本号只数已提交过的版本，起草中被丢弃的计划不占号。
                    let reviewed = plans
                        .iter()
                        .filter(|other| other.status != PlanStatus::Draft)
                        .count();
                    u32::try_from(reviewed)
                        .unwrap_or(u32::MAX)
                        .saturating_add(1)
                } else {
                    plan.version
                };
                (plan, previous, version)
            };
            let review = plan.status == PlanStatus::Draft && ctx.config.auto_plan_review;
            let mut submitted = plan;
            if submitted.status != PlanStatus::Draft {
                return Ok(ToolOutcome::end_prompt(submitted_message(&submitted)));
            }
            submitted.status = PlanStatus::Submitted;
            submitted.version = version;
            if submitted.previous_plan_id.is_none() {
                submitted.previous_plan_id =
                    previous.as_ref().map(|previous| previous.plan_id.clone());
            }
            let mut payload = EntryPayload::plan(&submitted, PlanStatus::Submitted);
            if let EntryPayload::Plan { contract, .. } = &mut payload {
                let state = ctx.state.lock().await;
                *contract = Some(
                    crate::service::contract::freeze(
                        &state,
                        &submitted,
                        args.recommended_execution_strategy,
                    )
                    .map_err(|s| ToolError::new("E_BAD_PAYLOAD", s))?,
                );
            }
            ctx.sessions
                .append(&ctx.session_id, payload)
                .await
                .map_err(|error| ToolError::new("E_PLAN_WRITE", error.to_string()))?;
            crate::service::queue::plan_checkpoint(
                &ctx.sessions,
                &ctx.op,
                Some(&submitted.plan_id),
                None,
            )
            .await
            .map_err(|error| ToolError::new("E_PLAN_WRITE", error.to_string()))?;
            if let Some(mut previous) = previous {
                previous.status = PlanStatus::Superseded;
                ctx.sessions
                    .append(
                        &ctx.session_id,
                        EntryPayload::plan(&previous, PlanStatus::Superseded),
                    )
                    .await
                    .map_err(|error| ToolError::new("E_PLAN_WRITE", error.to_string()))?;
                ctx.op.emit(SessionUpdate::PlanUpdated { plan: previous });
            }
            let summary = submitted_message(&submitted);
            ctx.op.emit(SessionUpdate::PlanSubmitted {
                plan: submitted.clone(),
            });
            if review {
                crate::service::prompt::review::begin(
                    &ctx.sessions,
                    &ctx.op,
                    Some(submitted.plan_id),
                    None,
                    None,
                    None,
                )
                .await
                .map_err(|e| ToolError::new("E_PLAN_WRITE", e.to_string()))?;
            }
            Ok(ToolOutcome::end_prompt(summary))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plan_payload_only_accepts_new_drafts() {
        for args in [
            serde_json::json!({"title":"A","markdown":123}),
            serde_json::json!({"title":"A","markdown":"B","edits":{}}),
            serde_json::json!({"tag":"0000","edits":{"insert":[{"after":1,"text":"x"}]}}),
        ] {
            let err = parse_plan_args(args).expect_err("应拒绝非首稿载荷");
            assert_eq!(err.code, "E_BAD_PAYLOAD");
            assert!(err.message.contains("edit"));
        }
    }
}
