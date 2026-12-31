//! 根会话直接处理本会话遗留项。独占租约不改变根 cwd、旧群阶段或交付权限。
use super::*;
use crate::tools::ToolCtx;
use serde_json::{Value, json};

fn eligible(row: &Registration, root: &str) -> bool {
    row.swarm.as_ref().is_some_and(|o| {
        o.phase == Phase::Leftover && o.binding.root == root && !o.transferred && !o.transferring
    })
}

pub(crate) fn available(home: &Path, root: &str) -> bool {
    let Ok(entries) = fs::read_dir(home.join("worktree-registry/swarm")) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_name().to_str().is_some_and(|id| {
            id.starts_with("wt_") && Registration::load(home, id).is_ok_and(|r| eligible(&r, root))
        })
    })
}

pub(crate) fn claimed(home: &Path, root: &str, b: &Boundary) -> bool {
    Registration::all(home).is_ok_and(|rows| {
        rows.iter().any(|r| {
            r.swarm.as_ref().is_some_and(|o| {
                o.phase == Phase::Claimed
                    && o.binding.root == root
                    && !o.transferred
                    && !o.transferring
                    && r.path.join(&o.scope) == b.root
                    && b.cwd == b.root
                    && verify(r).is_ok()
            })
        })
    })
}

pub(crate) async fn run(ctx: ToolCtx, args: Value) -> Result<Value> {
    let cfg = ctx.live_config();
    let state = ctx.state.lock().await.metadata();
    if state.session.is_subagent()
        || state.plan_active
        || state.turbo_root
        || state.boost_root
        || state.read_only_agent
        || ctx.cancel.is_cancelled()
        || !ctx.core.sessions.holds_write_lease(&ctx.session_id)
        || !crate::swarm::supported(&ctx.op.capabilities.frontend)
    {
        return Err(invalid());
    }
    let rows: Vec<_> = Registration::all(&cfg.home)?
        .into_iter()
        .filter(|r| eligible(r, &ctx.session_id))
        .collect();
    if args["action"] == "list" {
        return Ok(json!(rows.iter().map(|r| json!({"id":r.manifest.id, "workspace":r.swarm.as_ref().map(|o| &o.binding.task), "branch":r.manifest.branch,"reason":r.error, "kept":r.keep})).collect::<Vec<_>>()));
    }
    let id = args["id"].as_str().ok_or_else(invalid)?;
    let initial = rows
        .iter()
        .find(|r| r.manifest.id == id)
        .ok_or_else(invalid)?;
    ctx.core
        .check_session_policy(&cfg, moc_protocol::SessionPermission::WorkspaceOnly)?;
    let task = owner(initial)?.binding.clone();
    let bound = {
        let guard = RepoGuard::acquire(&cfg.home, initial.repo()).await?;
        let mut row = task.load(&cfg.home)?;
        if !eligible(&row, &ctx.session_id) || row.keep || batch::pending(&cfg.home, &row)? {
            return Err(invalid());
        }
        let bound = boundary(&cfg, &row, false)?;
        change(&mut row)?.phase = Phase::Claimed;
        row.save(&cfg.home, &guard)?;
        bound
    };
    let outcome = async {
        match args["action"].as_str() {
            Some("assign") => {
                let request = args["task"].as_str().filter(|s| !s.trim().is_empty()).ok_or_else(invalid)?;
                let (report, _) = crate::agents::turbo::run(&ctx.core, &ctx.op, bound, &ctx.model, &task.task, moc_llm::Message::user_text(request)).await?;
                Ok(json!({"status":report.status,"report":report.evidence,"checks":report.commands}))
            }
            Some("deliver") => {
                let commands: Vec<String> = serde_json::from_value(args["checks"].clone()).map_err(|_| invalid())?;
                let mut batch = batch::Batch::compose(&cfg, vec![task.clone()]).await?;
                batch.verify(&ctx, &commands).await?;
                batch.commit(&ctx).await?;
                Ok(json!({"delivery":batch.id, "committed":false}))
            }
            Some("commit") => {
                let files: Vec<String> = serde_json::from_value(args["files"].clone()).map_err(|_| invalid())?;
                let message = args["message"].as_str().ok_or_else(invalid)?.to_owned();
                let commit = branch::Commit::preview(&cfg, &task, &files, message).await?;
                crate::tools::ask::confirm_choice(&ctx, "swarm_commit", &commit.question(&cfg.home)?).await.map_err(|_| invalid())?;
                let (branch, sha) = commit.apply(&ctx).await?;
                Ok(json!({"branch":branch,"sha":sha}))
            }
            _ => Err(invalid()),
        }
    }.await;
    let guard = RepoGuard::acquire(&cfg.home, initial.repo()).await?;
    let mut row = task.load(&cfg.home)?;
    if owner(&row)?.phase != Phase::Checking {
        if outcome.is_ok() {
            release::settle(&cfg.home, &guard, &mut row, None).await?;
        } else {
            change(&mut row)?.phase = Phase::Leftover;
            row.save(&cfg.home, &guard)?;
        }
    }
    outcome
}
