//! 根工具只接受意图和证据解释；成功状态来自实际子会话、沙盒退出码和交付日志。
use super::{
    Result,
    delivery::Journal,
    error, scheduler,
    snapshot::{Image, delta},
    task::{Plan, Task},
    verify, workspace,
};
use crate::service::to_rpc;
use crate::tools::{Tier, Tool, ToolControl, ToolCtx, ToolError, ToolOutcome, schema};
use futures_util::future::BoxFuture;
use moc_protocol::{RpcError, SessionUpdate, TurboPhase, TurboSelection};
use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) struct TurboTool;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    id: String,
    action: Action,
}

impl Decision {
    pub(crate) async fn submit(self, ctx: &ToolCtx) -> std::result::Result<ToolOutcome, ToolError> {
        if ctx.permission_epoch.changed.is_cancelled() {
            return Err(ToolError::permission_changed());
        }
        dispatch(ctx, &self.id, self.action)
            .await
            .map_err(|e| ToolError::new("E_TURBO", e.to_string()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Plan {
        write: bool,
        groups: Vec<Plan>,
    },
    Advance,
    Inspect {
        candidate: String,
    },
    Select {
        candidate: String,
        reason: String,
    },
    Rework {
        candidate: String,
        reason: String,
    },
    Respond {
        through: u64,
        reason: String,
        question: bool,
        #[serde(default)]
        affected: Vec<String>,
    },
    Deliver {
        reason: String,
        preparation: Option<String>,
    },
    Pause {
        reason: String,
    },
}

impl Tool for TurboTool {
    fn name(&self) -> &'static str {
        "turbo"
    }
    fn description(&self) -> &'static str {
        "Coordinate Turbo. Only Core verifies and writes back. In execute, submit each non-inspect action as the only host call; execute returns the result after the script exits successfully."
    }
    fn tier(&self) -> Tier {
        Tier::Read
    }
    fn parallel_safe(&self) -> bool {
        false
    }
    fn def(&self) -> moc_llm::ToolDef {
        moc_llm::ToolDef::new(
            "turbo",
            schema(
                json!({
                    "task_id":{"type":"string"},
                    "action":{"enum":["plan","advance","inspect","select","rework","respond","deliver","pause"]},
                "preparation":{"type":"string","description":"After checking the final image pass its preparation ID to confirm delivery."},
                    "write":{"type":"boolean","description":"True ONLY for an explicit user request to change project files. Never for investigation or ambiguity."},
                    "groups":{"type":"array","items":{"type":"object","additionalProperties":false,"properties":{
                        "id":{"type":"string"},"objective":{"type":"string"},"depends":{"type":"array","items":{"type":"string"}},
                        "directions":{"type":"array","items":{"type":"string"}},"research":{"type":"boolean"},"bug":{"type":"boolean"}
                    },"required":["id","objective","directions"]}},
                    "candidate":{"type":"string"},"reason":{"type":"string"},"through":{"type":"integer"},"question":{"type":"boolean"},"affected":{"type":"array","items":{"type":"string"}}
                }),
                &["task_id", "action"],
            ),
        )
    }
    fn run<'a>(
        &'a self,
        ctx: &'a ToolCtx,
        mut args: Value,
    ) -> BoxFuture<'a, std::result::Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            let Some(Value::String(id)) = args.as_object_mut().and_then(|o| o.remove("task_id"))
            else {
                return Err(ToolError::new("E_BAD_PAYLOAD", "Missing task_id"));
            };
            let action = serde_json::from_value(args)
                .map_err(|e| ToolError::new("E_BAD_PAYLOAD", e.to_string()))?;
            let decision = Decision { id, action };
            if ctx.nested && !matches!(decision.action, Action::Inspect { .. }) {
                let mut outcome = ToolOutcome::success(
                    "Turbo action queued until the script exits successfully.",
                );
                outcome.control = ToolControl::Turbo(Box::new(decision));
                return Ok(outcome);
            }
            decision.submit(ctx).await
        })
    }
}

async fn dispatch(ctx: &ToolCtx, id: &str, action: Action) -> Result<ToolOutcome> {
    let runtime = ctx.core.runtime(&ctx.session_id).await;
    let mut gate = runtime.turbo.gate.lock().await;
    let live = gate.as_mut().ok_or_else(|| error("No active Turbo task"))?;
    live.validate(&ctx.op.operation_id)?;
    if ctx.subagent
        || live.task.summary.task_id != id
        || !ctx
            .turbo
            .as_ref()
            .is_some_and(|b| std::sync::Arc::ptr_eq(b, &live.boundary))
    {
        return Err(error("Stale Turbo task"));
    }
    if live.task.pending()
        && !matches!(
            action,
            Action::Respond { .. } | Action::Inspect { .. } | Action::Pause { .. }
        )
    {
        return Err(error("Process pending input first"));
    }
    if live.task.summary.phase == TurboPhase::Paused && !matches!(action, Action::Inspect { .. }) {
        return Err(error(
            "Task paused. Summarize the blocker and wait for the user to resume.",
        ));
    }
    if live.task.summary.phase == TurboPhase::Integrating
        && matches!(action, Action::Select { .. } | Action::Rework { .. })
    {
        return Err(error(
            "Integration in progress; use deliver to continue or pause to stop.",
        ));
    }
    match action {
        Action::Plan { write, groups } => {
            if !live.task.groups.is_empty() {
                return Err(error("Groups already assigned. Use advance or rework."));
            }
            let groups = live.task.plan(groups, write)?;
            let write = groups.iter().any(|g| !g.plan.research);
            let store = live.store.clone();
            drop(gate);
            let repo = workspace::initialize(ctx, &store, write).await?;
            let mut gate = runtime.turbo.gate.lock().await;
            let live = gate.as_mut().ok_or_else(|| error("Task ended"))?;
            live.validate(&ctx.op.operation_id)?;
            live.store = workspace::restricted(&store, &repo, ctx)?;
            live.task.summary.message = if repo.initialized {
                "已初始化 Git 仓库，未暂存或提交文件".into()
            } else {
                String::new()
            };
            live.task.repo = Some(repo);
            live.task.groups = groups;
            live.task.summary.phase = TurboPhase::Running;
            live.save(&ctx.core).await?;
            drop(gate);
            return scheduler::drive(ctx).await.map(ToolOutcome::success);
        }
        Action::Advance => {
            if live.task.groups.is_empty() {
                return Err(error("Plan the task first"));
            }
            if live.task.summary.phase == TurboPhase::Integrating {
                let (task, store) = (live.task.clone(), live.store.clone());
                drop(gate);
                return deliver(ctx, task, store, None).await;
            }
            drop(gate);
            return scheduler::drive(ctx).await.map(ToolOutcome::success);
        }
        Action::Inspect { candidate } => {
            return workspace::detail(&live.task, &live.store, &candidate)
                .map(ToolOutcome::success);
        }
        Action::Select { candidate, reason } => {
            if live.task.config.selection != TurboSelection::Best {
                return Err(error("Selection belongs to the user or Core"));
            }
            live.choose(&candidate, &reason, false)?;
        }
        Action::Rework { candidate, reason } => live.rework(&candidate, &reason)?,
        Action::Respond {
            through,
            reason,
            question,
            affected,
        } => {
            live.respond(through, &reason, &affected, question)?;
            live.save(&ctx.core).await?;
            drop(gate);
            if !question {
                runtime.turbo.cancel_final().await;
            }
            ctx.op.emit(SessionUpdate::GuardNotice {
                prompt_id: ctx.prompt_id.clone(),
                message: reason,
                terminal: false,
                transient: false,
            });
            return Ok(ToolOutcome::success(
                "Input processed. Continue with advance.",
            ));
        }
        Action::Pause { reason } => live.pause(&reason),
        Action::Deliver {
            reason,
            preparation,
        } => {
            if !live.task.ready() || !live.cancels.is_empty() || reason.trim().is_empty() {
                return Err(error(
                    "Select one verified implementation per group and wait for outstanding work",
                ));
            }
            live.task.summary.phase = TurboPhase::Integrating;
            live.task.summary.message = reason;
            live.save(&ctx.core).await?;
            let (task, store) = (live.task.clone(), live.store.clone());
            drop(gate);
            return deliver(ctx, task, store, preparation).await;
        }
    }
    live.save(&ctx.core).await?;
    Ok(ToolOutcome::success(
        serde_json::to_string(&live.task.summary).map_err(error)?,
    ))
}

struct FinalResult {
    checks: Vec<super::task::Check>,
    journal: Option<(Journal, Image)>,
}

pub(super) struct FinalCheck {
    cancel: tokio_util::sync::CancellationToken,
    handle: tokio::task::JoinHandle<Result<FinalResult>>,
    reason: String,
}

impl super::task::Runtime {
    pub(super) async fn cancel_final(&self) {
        if let Some(job) = self.final_check.lock().await.take() {
            job.cancel.cancel();
            let _ = job.handle.await;
        }
    }
}

async fn check_final(
    ctx: &ToolCtx,
    task: &Task,
    store: &super::snapshot::Store,
) -> Result<FinalResult> {
    let repo = task.repo.as_ref().ok_or_else(|| error("No repository"))?;
    let write = task.groups.iter().any(|g| !g.plan.research);
    let mut checks = Vec::new();
    let mut journal = None;
    if write {
        let (latest, output) = workspace::prepare_delivery(ctx, task, store).await?;
        let commands = task
            .groups
            .iter()
            .filter(|g| !g.plan.research)
            .flat_map(|g| g.tester().commands.iter().cloned())
            .collect::<Vec<_>>();
        checks = verify::verify_image(ctx, task, store, &output, &commands, "final").await?;
        journal = Some((Journal::new(delta(&latest, &output)), latest));
    }
    for g in task.groups.iter().filter(|g| g.plan.research) {
        let work = workspace::Workspace::open(ctx, repo, store, "research", None).await?;
        let commands = &g.tester().commands;
        checks.extend(
            verify::check(
                ctx,
                &work,
                repo,
                store,
                &Default::default(),
                commands,
                task.summary.revision,
            )
            .await?,
        );
    }
    Ok(FinalResult { checks, journal })
}

async fn deliver(
    ctx: &ToolCtx,
    task: Task,
    store: super::snapshot::Store,
    preparation: Option<String>,
) -> Result<ToolOutcome> {
    let runtime = ctx.core.runtime(&ctx.session_id).await;
    let mut pending = runtime.turbo.final_check.lock().await;
    let job = pending.get_or_insert_with(|| {
        let mut child = ctx.clone();
        child.cancel = ctx.cancel.child_token();
        let cancel = child.cancel.clone();
        let request = task.clone();
        let store = store.clone();
        let handle = tokio::spawn(async move { check_final(&child, &request, &store).await });
        FinalCheck {
            cancel,
            handle,
            reason: task.summary.message.clone(),
        }
    });
    let result = loop {
        tokio::select! {
            biased;
            _=ctx.cancel.cancelled()=>return Err(crate::CoreError::Cancelled),
            _=runtime.turbo.wake.notified()=>{
                if runtime.turbo.gate.lock().await.as_ref().is_some_and(|l| l.task.pending()) {
                    return Ok(ToolOutcome::success("New input received. Respond first, then advance to resume integration."));
                }
            }
            done=&mut job.handle=>break done.map_err(error).and_then(|r|r),
        }
    };
    let reason = pending.take().unwrap().reason;
    drop(pending);
    let repo = task.repo.as_ref().ok_or_else(|| error("No repository"))?;
    let mut gate = runtime.turbo.gate.lock().await;
    let live = gate.as_mut().ok_or_else(|| error("Task ended"))?;
    live.validate(&ctx.op.operation_id)?;
    if live.task.pending() || live.task.summary.version != task.summary.version {
        return Err(error("Input or selection changed; process it and reverify"));
    }
    let FinalResult { checks, journal } = match result {
        Ok(result) => result,
        Err(e) => {
            live.pause(&e.to_string());
            live.save(&ctx.core).await?;
            return Err(e);
        }
    };
    let mut outcome = ToolOutcome::success(reason.clone());
    live.task.summary.verification_ms += checks.iter().map(|c| c.elapsed_ms).sum::<u64>();
    live.task.checks = checks;
    if let Some(c) = live.task.checks.iter().find(|c| c.code != 0) {
        let e = error(format!("Integration failed: {}\n{}", c.command, c.output));
        live.task.summary.phase = TurboPhase::Running;
        live.task.summary.message = e.to_string().chars().take(512).collect();
        live.save(&ctx.core).await?;
        return Err(e);
    }
    let run = crate::tools::acceptance::active(&*ctx.state.lock().await).cloned();
    if let Some(run) = run {
        let image = json!([
            run.run_id,
            task.summary.revision,
            task.groups.iter().map(|g| &g.selected).collect::<Vec<_>>(),
            &journal
        ]);
        if live.task.prepared.as_ref().is_none_or(|(_, v)| *v != image) {
            let key = crate::ids::entry_id();
            live.task.prepared = Some((key.clone(), image));
            live.task.summary.phase = TurboPhase::Running;
            live.save(&ctx.core).await?;
            let mut reset = run;
            for item in &mut reset.results {
                item.evidence.clear();
                item.status = moc_protocol::PlanItemStatus::Pending;
            }
            reset.status = moc_protocol::PlanRunStatus::Starting;
            ctx.sessions
                .append(
                    &ctx.session_id,
                    crate::service::contract::activity(crate::session::entries::PlanActivity::Run(
                        reset,
                    )),
                )
                .await
                .map_err(error)?;
            return Ok(ToolOutcome::success(format!(
                "Final image prepared, not delivered. Register checks via plan_check and repeat deliver with preparation={key}. Checks: {}",
                json!(live.task.checks)
            )));
        }
        if live.task.prepared.as_ref().map(|p| &p.0) != preparation.as_ref()
            || !crate::tools::acceptance::ready(&*ctx.state.lock().await, true)
        {
            live.task.summary.phase = TurboPhase::Running;
            live.save(&ctx.core).await?;
            return Err(error("Confirm the prepared image after plan_check"));
        }
    }
    if let Some((mut journal, verified_base)) = journal {
        workspace::authorize(ctx, repo, &journal.patch)?;
        outcome.diff = Some(workspace::diff(&store, &repo.root, &journal.patch)?);
        live.task.writing = true;
        live.flush()?;
        if let Err(e) = journal.commit(ctx, &store, repo, &verified_base).await {
            live.task.writing = store.dir.join("delivery.json").exists();
            live.pause(&e.to_string());
            live.save(&ctx.core).await?;
            return Err(e);
        }
        for (path, (before, after)) in &journal.patch {
            let path = repo.root.join(path);
            ctx.anchors.invalidate(&path);
            if let (Some(before), Some(after)) = (before, after)
                && let Ok(meta) = std::fs::metadata(&path)
            {
                ctx.anchors.push_undo(
                    path,
                    store.bytes(before)?,
                    crate::hashline::SnapshotId::from_metadata_and_bytes(
                        &meta,
                        &store.bytes(after)?,
                    ),
                );
            }
        }
    }
    live.task.writing = false;
    live.task.summary.message = reason;
    live.task.summary.phase = TurboPhase::Delivered;
    live.save(&ctx.core).await?;
    Ok(outcome)
}

pub(crate) async fn reminder(
    record: &crate::session::SessionRecord,
) -> std::result::Result<Option<String>, RpcError> {
    if !record.state.lock().await.turbo_active() {
        return Ok(None);
    }
    let Some((task, _)) = Task::read(record).await.map_err(to_rpc)? else {
        return Ok(None);
    };
    if task.summary.phase == TurboPhase::Paused {
        return Ok(Some("Turbo paused. Tell the user why, what was verified and how to resume. Do not claim delivery.".into()));
    }
    let pending: Vec<_> = task
        .receipts
        .iter()
        .filter(|r| r.delivered && !r.withdrawn && r.decision.is_none())
        .map(|r| r.id)
        .collect();
    Ok(Some(format!(
        "You lead one Turbo task. Use the turbo tool with task_id={} and one action at a time. Strategy: {:?}; selection: {:?}. Current: {:?}, pending input ids {:?}.\nPlan once: write=true ONLY for explicit changes authorized by the user. For uncertainty, investigation or no-edit instructions set write=false. Split independent scopes into groups with explicit dependencies. Give one direction for simple changes, several alternatives for difficult parts. Mark bug fixes bug=true and read-only groups research=true. Core runs an independent tester for each group.\nUse advance to run ready work and wait. Inspect reports, tests and diffs with inspect(candidate). Missing coverage requires rework of the tester; incorrect code requires rework of its author with a concrete reason. Never accept weakened tests. For best selection wait for all alternatives and select one passed candidate per group, explaining requirement coverage, regressions and complexity. Otherwise let Core or the user select. Verify research against primary evidence and counterexamples.\nFor each pending input respond(through=id,reason=reply in user's language,question=true ONLY for questions without new evidence or requirements,affected=group ids or [] for all). Do not invalidate unrelated work. Then advance. Use deliver(reason) for final verification and single writeback. On external blockers, conflicts or repeated lack of progress pause(reason) and explain. Never answer as finished until delivery.",
        task.summary.task_id,
        task.config.strategy,
        task.config.selection,
        task.summary.phase,
        pending
    )))
}
