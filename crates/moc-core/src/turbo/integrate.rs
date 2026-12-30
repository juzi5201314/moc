//! 仅协作增量的冲突交给整合者。缓存按实际冲突内容绑定，不把缓存当验收凭证。
use super::{
    Result, error, load, persist,
    snapshot::{Image, Patch, Store, delta, fingerprint},
    task::{Check, Task},
    verify,
    workspace::Workspace,
};
use crate::tools::ToolCtx;
use moc_llm::{ContentPart, Message, Role};

pub(super) async fn merge(
    ctx: Option<&ToolCtx>,
    task: &Task,
    store: &Store,
    image: &mut Image,
    patch: &Patch,
    owner: &str,
    acceptance: &[&Patch],
) -> Result<bool> {
    let validate = async |merged: &Image| -> Result<()> {
        // 最后一项是本组合入的验收。前置组已核对过，只在本次补丁触及其验收文件时重查。
        for (i, tests) in acceptance.iter().enumerate() {
            if i + 1 == acceptance.len() || tests.keys().any(|path| patch.contains_key(path)) {
                verify::preserve_acceptance(store, merged, tests).await?;
            }
        }
        Ok(())
    };
    let paths = store.merge(image, patch, true).await?;
    if paths.is_empty() {
        validate(image).await?;
        return Ok(false);
    }
    let ctx = ctx.ok_or_else(|| error("前置任务有冲突"))?;
    let runtime = ctx.core.runtime(&ctx.session_id).await;
    let _integrator = runtime.turbo.integration.lock().await;
    let key = fingerprint(&(&*image, patch, owner, &paths))?;
    let file = store.dir.join(format!("merge-{key}.json"));
    if file.try_exists()? {
        let saved: Patch = load(&file)?;
        store.apply(image, &saved).await?;
        validate(image).await?;
        return Ok(true);
    }
    let repo = task.repo.as_ref().ok_or_else(|| error("缺少仓库"))?;
    let mut parts = task.helper_parts(ctx).await?;
    let names = paths
        .iter()
        .map(|s| {
            std::path::Path::new(s)
                .strip_prefix(&store.scope)
                .map_err(error)
        })
        .collect::<Result<Vec<_>>>()?;
    parts.push(ContentPart::Text(format!("Resolve only the marked internal conflicts in {names:?} for {owner}. Preserve the behavior of both cooperating scopes and every acceptance assertion. Never weaken tests or change unrelated files. Core will run the checks. Yield a brief explanation or a blocker.")));
    let input = Message {
        role: Role::User,
        content: parts.into(),
    };
    let work = Workspace::open(ctx, repo, store, "integrate", Some(image)).await?;
    let result = async {
        let op = ctx.op.with_cancel(ctx.cancel.clone());
        let delivery = crate::agents::turbo::run(
            &ctx.core,
            &op,
            work.boundary.clone(),
            &task.parent,
            "integrate",
            input,
        )
        .await;
        let merged = work.freeze(repo, store, image).await?;
        let (report, tokens) = delivery?;
        if report.status != "done" {
            return Err(error(report.evidence));
        }
        let change = delta(image, &merged);
        if change.len() != paths.len() {
            return Err(error("整合者没有只处理指定冲突"));
        }
        for path in &paths {
            let Some((_, Some(blob))) = change.get(path) else {
                return Err(error(format!("未解决冲突：{path}")));
            };
            if store.text(blob)?.lines().any(|s| {
                s.starts_with("<<<<<<<") || s.starts_with(">>>>>>>") || s.starts_with("|||||||")
            }) {
                return Err(error(format!("仍有冲突标记：{path}")));
            }
        }
        if ctx.cancel.is_cancelled() {
            return Err(crate::CoreError::Cancelled);
        }
        validate(&merged).await?;
        persist(&file, &change)?;
        *image = merged;
        if let Some(live) = runtime.turbo.gate.lock().await.as_mut() {
            live.task.summary.tokens += tokens;
        }
        Ok(true)
    }
    .await;
    work.close(ctx, repo).await?;
    result
}

pub(super) async fn verify_base(
    ctx: &ToolCtx,
    task: &Task,
    store: &Store,
    image: &Image,
    commands: &[String],
) -> Result<()> {
    let runtime = ctx.core.runtime(&ctx.session_id).await;
    let _integrator = runtime.turbo.integration.lock().await;
    let key = fingerprint(&(image, commands, task.summary.revision))?;
    let file = store.dir.join(format!("base-check-{key}.json"));
    let checks: Vec<Check> = if file.try_exists()? {
        load(&file)?
    } else {
        let checks = verify::verify_image(ctx, task, store, image, commands, "base").await?;
        if checks.iter().all(|c| c.code == 0) {
            persist(&file, &checks)?;
        }
        checks
    };
    if checks.len() != commands.len() || checks.iter().any(|c| c.code != 0 || c.fingerprint != key)
    {
        return Err(error("前置冲突解决后未通过验收"));
    }
    Ok(())
}
