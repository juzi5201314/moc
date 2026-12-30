//! 根工具驱动 JoinSet，助手独立运行。等待期间不持有 gate，补充输入和人工选择可以唤醒主模型。
use super::{
    Result, error,
    snapshot::{Image, Patch, Store, delta, fingerprint},
    task::{Check, Live, Task},
    verify,
    workspace::{self, Workspace},
};
use crate::tools::ToolCtx;
use moc_llm::{ContentPart, Message, Role};
use moc_protocol::{TurboPhase, TurboSelection, TurboStatus as Status};
use std::time::Instant;

pub(super) struct Completion {
    id: String,
    generation: u64,
    outcome: Result<Output>,
}

enum Output {
    Helper {
        change: Patch,
        report: crate::agents::turbo::Report,
        base: String,
        tokens: u64,
    },
    Checks(Vec<Check>, Patch),
}

impl Live {
    fn next(&self) -> Option<(usize, usize, bool)> {
        let trees = self
            .cancels
            .keys()
            .filter(|id| {
                self.task
                    .item(id)
                    .is_ok_and(|(i, _)| !self.task.groups[i].plan.research)
            })
            .count();
        // 先消费冻结版本，尤其在只有一个目录时不能让作者等验收者释放目录。
        for checking in [true, false] {
            for (i, g) in self.task.groups.iter().enumerate() {
                if !self.task.available(i) {
                    continue;
                }
                if !g.plan.research && trees >= self.task.config.max_worktrees {
                    continue;
                }
                for (j, v) in g.versions.iter().enumerate() {
                    if self.cancels.contains_key(&v.info.id) {
                        continue;
                    }
                    if checking
                        && v.info.status == Status::Ready
                        && (v.tester || g.tester().info.status == Status::Passed)
                    {
                        return Some((i, j, true));
                    }
                    if !checking && v.info.status == Status::Queued {
                        return Some((i, j, false));
                    }
                }
            }
        }
        None
    }

    fn message(&self, i: usize, j: usize) -> Result<Message> {
        let group = &self.task.groups[i];
        let v = &group.versions[j];
        let mut parts = self.input(&self.task.summary.task_id)?.content.to_vec();
        for r in &self.task.receipts {
            if r.decision.as_deref().is_some_and(|s| !s.is_empty()) {
                parts.extend(self.input(&r.entry)?.content.iter().cloned());
            }
        }
        let duty = match (group.plan.research, v.tester) {
            (true, true) => {
                "Independently seek counterexamples. Supply repeatable, read-only commands to verify primary sources and key claims. Do not write."
            }
            (true, false) => {
                "Investigate the requested direction without writing. Cite primary evidence with paths, lines and reproducible reasoning."
            }
            (false, true) => {
                "Independently derive acceptance criteria from the original task. Inspect existing tests and ADD missing executable coverage, including boundaries. If no framework exists, write a repeatable minimal test. Change only tests. Supply focused, deterministic foreground commands that exercise the criteria. For a bug, reproduce the failure on this baseline. Do not implement the fix."
            }
            (false, false) => {
                "Implement ONLY the assigned scope. Do not weaken, remove or skip tests. An independent tester owns acceptance. Prefer reasoning and focused checks over full builds."
            }
        };
        let mut context = String::new();
        for dependency in &group.plan.depends {
            if let Some(winner) = self
                .task
                .groups
                .iter()
                .find(|g| g.plan.id == *dependency)
                .and_then(|g| g.winner())
            {
                context.push_str(&format!(
                    "\n{}: {}",
                    dependency,
                    winner.report.chars().take(2000).collect::<String>()
                ));
            }
        }
        parts.push(ContentPart::Text(format!("\nTurbo group: {}\nScope: {}\nDirection: {}\n{}\nUse relative paths. No staging, installation outside the sandbox or deployment. Only the tester supplies acceptance commands.\nDependency evidence: {}\nPrior counterexample: {}",group.plan.id,group.plan.objective,v.info.direction,duty,context,v.feedback)));
        Ok(Message {
            role: Role::User,
            content: parts.into(),
        })
    }

    fn consume(&mut self, done: Completion) -> Result<()> {
        let Some(cancel) = self.cancels.remove(&done.id) else {
            return Ok(());
        };
        let (i, j) = self.task.item(&done.id)?;
        let g = &mut self.task.groups[i];
        if cancel.is_cancelled() || done.generation != g.generation || g.selected.is_some() {
            return Ok(());
        }
        let v = &mut g.versions[j];
        match done.outcome {
            Err(e) => {
                v.info.reason = e.to_string().chars().take(1024).collect();
                v.info.status = Status::Failed;
            }
            Ok(Output::Helper {
                change,
                report,
                base,
                tokens,
            }) => {
                self.task.summary.tokens += tokens;
                if !g.base.is_empty() && g.base != base {
                    return Err(error("基线指纹不一致"));
                }
                g.base = base;
                v.info.files = change.len() as u32;
                v.change = change;
                v.commands = report.commands;
                v.report = report.evidence;
                v.info.reason = v.report.chars().take(240).collect();
                v.info.status = if report.status != "done" {
                    Status::Failed
                } else if v.tester && v.commands.is_empty() {
                    v.info.reason = moc_i18n::t!("core.turbo.needs_checks").into_owned();
                    Status::Failed
                } else {
                    Status::Ready
                };
            }
            Ok(Output::Checks(checks, tested)) => {
                self.task.summary.verification_ms +=
                    checks.iter().map(|c| c.elapsed_ms).sum::<u64>();
                let failure = checks.iter().find(|c| c.code != 0);
                let passed = !checks.is_empty()
                    && if v.tester && !g.plan.research {
                        !checks.iter().any(|c| matches!(c.code, 126 | 127))
                            && (!g.plan.bug || failure.is_some())
                    } else {
                        failure.is_none()
                    };
                v.info.status = if passed {
                    Status::Passed
                } else {
                    Status::Failed
                };
                if passed {
                    v.tested = tested;
                }
                v.info.tests = checks.len() as u32;
                if !passed {
                    v.info.reason = failure
                        .map(|c| {
                            format!(
                                "{} (exit {}) {}",
                                c.command,
                                c.code,
                                c.output.chars().take(360).collect::<String>()
                            )
                        })
                        .unwrap_or_else(|| moc_i18n::t!("core.turbo.reproduce").into_owned());
                }
                if v.tester {
                    g.baseline = checks.clone();
                }
                v.checks = checks;
            }
        }
        Ok(())
    }
}

async fn execute(
    ctx: ToolCtx,
    task: Task,
    store: Store,
    i: usize,
    j: usize,
    input: Option<Message>,
) -> Result<Output> {
    let g = &task.groups[i];
    let v = &g.versions[j];
    let repo = task.repo.as_ref().ok_or_else(|| error("缺少仓库"))?;
    let mut image = if g.plan.research {
        Image::new()
    } else {
        workspace::compose(Some(&ctx), &task, &store, Some(i)).await?
    };
    let base = fingerprint(&image)?;
    if !g.base.is_empty() && g.base != base {
        return Err(error("前置任务已变化"));
    }
    if let Some(input) = input {
        let baseline = image.clone();
        store.apply(&mut image, &v.change).await?;
        let work = Workspace::open(
            &ctx,
            repo,
            &store,
            &v.info.id,
            (!g.plan.research).then_some(&image),
        )
        .await?;
        let result = async {
            let model = ctx.config.resolve_model(&v.info.model)?;
            crate::service::prompt::boost::compatible(&input, model.capabilities)
                .map_err(|e| error(e.message))?;
            let op = ctx.op.with_cancel(ctx.cancel.clone());
            let delivery = crate::agents::turbo::run(
                &ctx.core,
                &op,
                work.boundary.clone(),
                &v.info.model,
                &v.info.id,
                input,
            )
            .await;
            let after = work.freeze(repo, &store, &image).await?;
            let change = delta(&baseline, &after);
            if !g.plan.research {
                let file = format!("{}-{}-{}.json", v.info.id, g.generation, v.info.attempt);
                super::persist(&store.dir.join("versions").join(file), &change)?;
            }
            let (report, tokens) = delivery?;
            if !g.plan.research && !v.tester && change.is_empty() {
                return Err(error("实现未生成变更"));
            }
            verify::protect_tests(&store, &change, v.tester)?;
            Ok(Output::Helper {
                change,
                report,
                base,
                tokens,
            })
        }
        .await;
        work.close(&ctx, repo).await?;
        result
    } else {
        let tester = g.tester();
        let baseline = image.clone();
        if !v.tester {
            store.apply(&mut image, &v.change).await?;
        }
        super::integrate::merge(
            Some(&ctx),
            &task,
            &store,
            &mut image,
            &tester.change,
            &v.info.id,
        )
        .await?;
        if !g.plan.research {
            verify::protect_tests(&store, &delta(&baseline, &image), false)?;
        }
        let checks = if g.plan.research {
            let work = Workspace::open(&ctx, repo, &store, &v.info.id, None).await?;
            verify::check(
                &ctx,
                &work,
                repo,
                &store,
                &image,
                &tester.commands,
                task.summary.revision,
            )
            .await?
        } else {
            verify::verify_image(&ctx, &task, &store, &image, &tester.commands, &v.info.id).await?
        };
        Ok(Output::Checks(checks, delta(&baseline, &image)))
    }
}

pub(super) async fn drive(ctx: &ToolCtx) -> Result<String> {
    let runtime = ctx.core.runtime(&ctx.session_id).await;
    let controller = &runtime.turbo;
    let mut work = controller.work.lock().await;
    loop {
        let mut gate = controller.gate.lock().await;
        let live = gate.as_mut().ok_or_else(|| error("没有活动任务"))?;
        live.validate(&ctx.op.operation_id)?;
        if live.task.pending() {
            return Ok(
                "New input pending. Read it and call respond before selecting or delivering."
                    .into(),
            );
        }
        if live.task.config.selection == TurboSelection::FirstVerified {
            for i in 0..live.task.groups.len() {
                let group = &live.task.groups[i];
                if group.selected.is_none()
                    && let Some(v) = group
                        .versions
                        .iter()
                        .find(|v| !v.tester && v.info.status == Status::Passed)
                {
                    live.choose(&v.info.id.clone(), "首个通过独立验收的实现", true)?;
                }
            }
        }
        while work.len() < live.task.config.max_helpers
            && let Some((i, j, checking)) = live.next()
        {
            let input = if checking {
                None
            } else {
                Some(live.message(i, j)?)
            };
            let g = &mut live.task.groups[i];
            let generation = g.generation;
            let info = &mut g.versions[j].info;
            if checking {
                info.status = Status::Testing;
            } else {
                info.status = Status::Working;
                info.attempt += 1;
            }
            let id = info.id.clone();
            let mut child = ctx.clone();
            child.cancel = ctx.cancel.child_token();
            live.cancels.insert(id.clone(), child.cancel.clone());
            let (task, store) = (live.task.clone(), live.store.clone());
            live.flush()?;
            work.spawn(async move {
                Completion {
                    id,
                    generation,
                    outcome: execute(child, task, store, i, j, input).await,
                }
            });
        }
        let manual = live.task.config.selection == TurboSelection::Manual
            && live.task.groups.iter().any(|g| {
                g.selected.is_none()
                    && g.settled()
                    && g.versions
                        .iter()
                        .any(|v| !v.tester && v.info.status == Status::Passed)
            });
        live.task.summary.phase = if manual {
            TurboPhase::Choosing
        } else {
            TurboPhase::Running
        };
        live.save(&ctx.core).await?;
        let selectable = live.task.config.selection == TurboSelection::Best
            && live.task.groups.iter().any(|g| {
                g.selected.is_none()
                    && g.settled()
                    && g.versions
                        .iter()
                        .any(|v| !v.tester && v.info.status == Status::Passed)
            });
        if selectable || (!manual && work.is_empty()) {
            return serde_json::to_string(&live.task.summary).map_err(error);
        }
        drop(gate);
        let start = Instant::now();
        let done = tokio::select! {
            _ = ctx.cancel.cancelled() => return Err(crate::CoreError::Cancelled),
            _ = controller.wake.notified() => None,
            result = work.join_next(), if !work.is_empty() => Some(result.unwrap().map_err(error)?),
        };
        let mut gate = controller.gate.lock().await;
        let live = gate.as_mut().ok_or_else(|| error("任务已终止"))?;
        live.validate(&ctx.op.operation_id)?;
        live.task.summary.wait_ms += start.elapsed().as_millis() as u64;
        if let Some(done) = done {
            live.consume(done)?;
        }
        if live.task.pending() {
            live.save(&ctx.core).await?;
        }
    }
}
