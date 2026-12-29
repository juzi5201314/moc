//! 计划工具：`plan` 保存或修订计划草稿，`exit_plan` 提交工作草稿并结束本轮。
//!
//! `plan` 的两种用法：`markdown` 全量写草稿（起草期复用同一个 `plan_id`，反复
//! 写是原地覆盖）；`edits` 按 tag + 行号增量修订——tag 与行号来自 `read` 的输出：
//! 有工作草稿时原地修订，没有草稿时以最近一版已评审计划为底播种新草稿。提交过
//! 的版本始终冻结，批注按行锚定它们。

use futures_util::future::BoxFuture;
use moc_llm::ToolDef;
use moc_protocol::{PlanInfo, PlanStatus, SessionUpdate};
use serde::Deserialize;
use serde_json::Value;

use super::edit::{bad_payload_error, edits_schema, error_outcome, redirect_output};
use super::{Tier, Tool, ToolCtx, ToolError, ToolOutcome, schema};
use crate::hashline::apply::{
    EditBatch, EditError, EditOp, EditOutput, EditRequest, apply_edit, diff_windows, encode_file,
    plan_edit,
};
use crate::session::entries::EntryPayload;

/// 单个计划文件的字节上限。
const MAX_PLAN_BYTES: usize = 512 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanArgs {
    title: Option<String>,
    markdown: Option<String>,
    tag: Option<String>,
    edits: Option<EditBatch>,
    #[serde(default)]
    resolved_decisions: Vec<crate::grill::ResolvedDecisionInput>,
}

fn parse_plan_args(args: Value) -> Result<PlanArgs, ToolError> {
    // 仅在调用方实际传入 `edits` 时附带 edits 写法速查，避免写 markdown 报错时产生误导。
    let has_edits = args.get("edits").is_some_and(|v| !v.is_null());
    serde_path_to_error::deserialize(args).map_err(|error| {
        if has_edits {
            bad_payload_error(error)
        } else {
            ToolError::new("E_BAD_PAYLOAD", error.to_string())
        }
    })
}

pub struct PlanTool;

impl Tool for PlanTool {
    fn name(&self) -> &'static str {
        "plan"
    }

    fn description(&self) -> &'static str {
        "Save or refine the plan draft: pass markdown (title required first time) to write/overwrite, or tag+edits from read or plan to patch the draft or last reviewed plan. Submit via exit_plan."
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
                    "title": {"type":"string","description":"Required for first draft; optional afterwards."},
                    "markdown": {"type":"string","description":"Full plan text (mutually exclusive with edits)."},
                    "tag": {"type":"string","description":"4-hex tag from [local://<id>.md#TAG] in read or plan output (required with edits)."},
                    "edits": edits_schema("Line-number edits like edit tool (provide at least one of replace, insert, or delete; mutually exclusive with markdown)."),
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
            let payload = args.to_string();
            let args = parse_plan_args(args)?;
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
            let title = normalized_title(args.title);
            match (args.markdown, args.edits) {
                (Some(markdown), None) => write_draft(ctx, title, markdown).await,
                (None, Some(batch)) => {
                    let edits = batch.into_ops().map_err(bad_payload_error)?;
                    apply_edits(ctx, title, args.tag, edits, payload).await
                }
                (None, None) => Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    "plan takes markdown (write the draft) or tag plus edits (line-number patch); read the plan file for its tag and line numbers",
                )),
                (Some(_), Some(_)) => Err(ToolError::new(
                    "E_BAD_PAYLOAD",
                    "pass markdown or edits, not both",
                )),
            }
        })
    }
}

fn normalized_title(title: Option<String>) -> Option<String> {
    title
        .map(|title| title.trim().to_owned())
        .filter(|title| !title.is_empty())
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
    title: Option<String>,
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
    let draft = {
        let state = ctx.state.lock().await;
        working_draft(&state).cloned()
    };
    let title = title
        .or_else(|| draft.as_ref().map(|plan| plan.title.clone()))
        .ok_or_else(|| {
            ToolError::new(
                "E_BAD_PAYLOAD",
                "plan title is required for the first draft",
            )
        })?;
    // 起草期复用同一个 plan_id：工作草稿是唯一活动计划，反复写是原地覆盖；
    // 只有经 exit_plan 提交的版本才占审阅版本号。
    let plan_id = draft
        .as_ref()
        .map(|plan| plan.plan_id.clone())
        .unwrap_or_else(crate::ids::plan_id);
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
        previous_plan_id: draft.and_then(|plan| plan.previous_plan_id),
        annotations: Vec::new(),
    };
    save_draft(ctx, &plan).await?;
    Ok(ToolOutcome::success(format!(
        "Plan {plan_id} saved at {path_text}. Read it to refine with edits, or call exit_plan to submit it for review."
    )))
}

/// `plan(edits)` 的修订目标：工作草稿原地修订，或以最近一版已评审计划为底播种。
enum EditTarget {
    /// 有工作草稿：tag 与行号指草稿文件，原地改。
    Patch(PlanInfo),
    /// 无草稿：tag 与行号指被评审版本，改出的结果另存为新草稿，底版保持冻结。
    Seed(PlanInfo),
}

async fn apply_edits(
    ctx: &ToolCtx,
    title: Option<String>,
    tag: Option<String>,
    edits: Vec<EditOp>,
    payload: String,
) -> Result<ToolOutcome, ToolError> {
    if edits.is_empty() {
        return Err(ToolError::new(
            "E_BAD_PAYLOAD",
            "edits must contain at least one item.",
        ));
    }
    let target = {
        let state = ctx.state.lock().await;
        let plans = &state.plans;
        if let Some(draft) = working_draft(&state) {
            EditTarget::Patch(draft.clone())
        } else {
            match plans
                .iter()
                .rev()
                .find(|plan| plan.status != PlanStatus::Draft)
            {
                Some(plan)
                    if plan.status == PlanStatus::Submitted && state.review_turn.is_none() =>
                {
                    return Err(ToolError::new(
                        "E_PLAN_UNDER_REVIEW",
                        format!(
                            "plan {} is under review; wait for the review result or start a new draft with markdown",
                            plan.plan_id
                        ),
                    ));
                }
                Some(plan) => EditTarget::Seed(plan.clone()),
                None => {
                    return Err(ToolError::new(
                        "E_PLAN_NOT_FOUND",
                        "no saved plan to edit; write one with markdown first",
                    ));
                }
            }
        }
    };
    let tag = tag.ok_or_else(|| ToolError::new("E_BAD_PAYLOAD", "tag is required with edits"))?;
    let base = match &target {
        EditTarget::Patch(plan) | EditTarget::Seed(plan) => plan,
    };
    let base_path = std::fs::canonicalize(ctx.paths.plans().join(format!("{}.md", base.plan_id)))
        .map_err(|error| ToolError::new("E_PLAN_READ", error.to_string()))?;
    let served = ctx.anchors.served(&base_path).unwrap_or_default();
    let request = EditRequest {
        path: base_path.to_string_lossy().into_owned(),
        tag,
        edits,
        move_lines: None,
    };
    let max_edits = ctx.config.tools.edit.max_edits;
    let max_bytes = ctx.config.tools.output.max_file_bytes.min(4 * 1024 * 1024);
    match target {
        EditTarget::Patch(draft) => {
            let output = match apply_edit(
                &ctx.cwd,
                &request,
                &served,
                None,
                &ctx.anchors,
                max_edits,
                max_bytes,
            )
            .await
            {
                Ok(output) => output,
                Err(EditError::Tool(content)) => {
                    return Ok(error_outcome(
                        ctx,
                        &request,
                        &base_path,
                        None,
                        Some(&draft.path),
                        content,
                    ));
                }
                Err(error) => return Err(ToolError::new("E_PLAN_WRITE", error.to_string())),
            };
            let changed = output.diff.is_some();
            observe_noop(ctx, payload, changed)?;
            if !changed {
                return Ok(ToolOutcome::success(output.content));
            }
            let markdown = tokio::fs::read_to_string(&base_path)
                .await
                .map_err(|error| ToolError::new("E_PLAN_READ", error.to_string()))?;
            let mut plan = draft;
            plan.markdown = markdown;
            if let Some(title) = title {
                plan.title = title;
            }
            save_draft(ctx, &plan).await?;
            Ok(saved_draft(ctx, output, &base_path, &base_path, &plan))
        }
        EditTarget::Seed(base) => {
            let edit_plan = match plan_edit(&ctx.cwd, &request, &served, None, max_edits, max_bytes)
            {
                Ok(edit_plan) => edit_plan,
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
            let plan_id = crate::ids::plan_id();
            let path = ctx.paths.plans().join(format!("{plan_id}.md"));
            let bytes = encode_file(&edit_plan.snapshot, &edit_plan.lines);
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
                title: title.unwrap_or(base.title),
                path: format!("local://{plan_id}.md"),
                markdown: String::from_utf8_lossy(&bytes).into_owned(),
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
    }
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
        "{}\n\nPlan draft {} saved at {}. Use the shown lines for further edits or call exit_plan to submit.",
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
            submitted.status = PlanStatus::Submitted;
            submitted.version = version;
            if submitted.previous_plan_id.is_none() {
                submitted.previous_plan_id =
                    previous.as_ref().map(|previous| previous.plan_id.clone());
            }
            ctx.sessions
                .append(
                    &ctx.session_id,
                    EntryPayload::plan(&submitted, PlanStatus::Submitted),
                )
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
    use crate::tools::edit::EDITS_FORMAT_HINT;

    #[test]
    fn plan_payload_errors_scope_edits_hint_to_edits_calls() {
        let markdown_err =
            parse_plan_args(serde_json::json!({"markdown": 123})).expect_err("类型错误应失败");
        assert_eq!(markdown_err.code, "E_BAD_PAYLOAD");
        assert!(
            !markdown_err.message.contains(EDITS_FORMAT_HINT),
            "写 markdown 报错不应误带 edits 提示：{}",
            markdown_err.message
        );

        let edits_err = parse_plan_args(serde_json::json!({
            "tag": "0000",
            "edits": {"insert": [{"from": 1, "text": "x"}]}
        }))
        .expect_err("错字段 edits 应失败");
        assert_eq!(edits_err.code, "E_BAD_PAYLOAD");
        assert!(
            edits_err.message.contains(EDITS_FORMAT_HINT),
            "edits 报错应附带写法提示：{}",
            edits_err.message
        );
    }
}
