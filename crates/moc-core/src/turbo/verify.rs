//! 只从受限 Bash 的真实退出证据生成检查结果，不接受模型报告的退出码。
use super::{
    Result, error,
    snapshot::{Blob, Image, Patch, Store, fingerprint},
    task::{Check, Task},
    workspace::Workspace,
};
use crate::{
    session::entries::ToolEvidence,
    tools::{ToolCtx, ToolOutput, bash::BashTool},
    worktree::turbo::Repo,
};
use std::time::Instant;

pub(super) async fn check(
    ctx: &ToolCtx,
    work: &Workspace,
    repo: &Repo,
    store: &Store,
    image: &Image,
    commands: &[String],
    revision: u64,
) -> Result<Vec<Check>> {
    run_checks(ctx, &work.boundary, image, commands, revision, || {
        work.freeze(repo, store, image)
    })
    .await
}

pub(crate) async fn run_checks<F, Fut>(
    ctx: &ToolCtx,
    boundary: &std::sync::Arc<super::Boundary>,
    image: &Image,
    commands: &[String],
    revision: u64,
    freeze: F,
) -> Result<Vec<Check>>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<Image>>,
{
    if commands.is_empty() {
        return Err(error("验收者未提供可执行检查"));
    }
    if commands.iter().any(|cmd| {
        let cmd = cmd.trim().trim_end_matches(';').trim();
        matches!(cmd, "" | ":" | "true" | "exit 0")
            || cmd.ends_with("|| true")
            || cmd.ends_with("|| :")
            || cmd.starts_with("echo ") && !cmd.contains('|')
    }) {
        return Err(error("验收命令没有可判定的退出状态，请补充可执行检查"));
    }
    if !crate::service::mode::tool_enabled(
        "bash",
        crate::tools::ToolOrigin::Builtin,
        false,
        &ctx.live_config(),
    ) {
        return Err(error("Bash 已禁用，不能执行验收"));
    }
    let mut ctx = ctx.clone();
    boundary.bind(&mut ctx);
    ctx.delivery = None;
    ctx.resume_wait = None;
    ctx.replay_dispatch = None;
    ctx.sandbox_scratch = Some(std::sync::Arc::new(crate::sandbox::SandboxScratch::new()?));
    let mut checks = Vec::new();
    let identity = fingerprint(&(image, commands, revision))?;
    for command in commands {
        let start = Instant::now();
        let args = serde_json::json!({"command":command,"description":"Run the isolated acceptance check","force_bash":true});
        let call = moc_llm::ToolCall::new(crate::ids::entry_id(), "bash", args.to_string());
        let outcome =
            crate::service::prompt::tools::run_authorized(&ctx, &call, &args, &BashTool, false)
                .await?
                .ok_or_else(|| error("验收期间权限已变化"))?;
        let output = match &outcome.content {
            ToolOutput::File { path, suffix } => {
                use std::io::{Read, Seek, SeekFrom};
                let mut log = std::fs::File::open(path)?;
                log.seek(SeekFrom::Start(log.metadata()?.len().saturating_sub(4096)))?;
                let mut bytes = Vec::new();
                log.take(4096).read_to_end(&mut bytes)?;
                format!("{}{suffix}", String::from_utf8_lossy(&bytes))
            }
            ToolOutput::Text(s) | ToolOutput::Verbatim(s) => s.clone(),
            _ => String::new(),
        };
        let Some(ToolEvidence::BashExit(code)) = outcome.evidence.as_deref() else {
            return Err(error(format!("无法确认验收命令是否执行：{output}")));
        };
        if ctx.cancel.is_cancelled() || freeze().await? != *image {
            return Err(error("验收期间源码变化或操作被取消"));
        }
        checks.push(Check {
            command: command.clone(),
            code: *code,
            output: output.chars().take(4096).collect(),
            fingerprint: identity.clone(),
            revision,
            elapsed_ms: start.elapsed().as_millis() as u64,
        });
    }
    Ok(checks)
}

pub(super) async fn verify_image(
    ctx: &ToolCtx,
    task: &Task,
    store: &Store,
    image: &Image,
    commands: &[String],
    id: &str,
) -> Result<Vec<Check>> {
    let repo = task.repo.as_ref().ok_or_else(|| error("缺少基线"))?;
    let work = Workspace::open(ctx, repo, store, id, Some(image)).await?;
    let result = async {
        let cache = work
            .boundary
            .cache
            .as_ref()
            .ok_or_else(|| error("缺少隔离构建目录"))?;
        let seed = super::checkouts::seed_path(store, image, commands)?;
        if !id.ends_with(".test") {
            super::checkouts::seed(seed.clone(), cache.clone(), false).await?;
        }
        if work.freeze(repo, store, image).await? != *image {
            return Err(error("验收副本与冻结版本不匹配"));
        }
        let checks = check(
            ctx,
            &work,
            repo,
            store,
            image,
            commands,
            task.summary.revision,
        )
        .await?;
        if id.ends_with(".test") && !ctx.cancel.is_cancelled() {
            super::checkouts::seed(seed, cache.clone(), true).await?;
        }
        Ok(checks)
    }
    .await;
    work.close(ctx, repo).await?;
    result
}

/// 在快照对象上取完整差异，不用前端有行数上限的展示 diff。独立标记新增行，避开 +++ 文件头。
async fn acceptance_diff(store: &Store, base: &Blob, file: &Blob) -> Result<String> {
    store.text(file)?;
    let diff = crate::worktree::turbo::git(
        &store.dir.join("objects"),
        &[
            "diff",
            "--no-index",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--text",
            "--unified=0",
            "--output-indicator-new=>",
            "--",
            &base.hash,
            &file.hash,
        ],
    )
    .await?;
    if !matches!(diff.code, Some(0 | 1)) {
        return Err(error(diff.stderr));
    }
    String::from_utf8(diff.stdout).map_err(error)
}

/// 相对同一基线比较，不能用原有的同名断言抵消新断言。每段新增行都必须按原顺序完整保留。
pub(super) async fn preserve_acceptance(store: &Store, image: &Image, tests: &Patch) -> Result<()> {
    for (path, (base, expected)) in tests {
        let lost = || error(format!("合成结果未保留独立验收：{path}"));
        let (Some(expected), Some(actual)) = (expected, image.get(path)) else {
            return Err(lost());
        };
        if expected == actual {
            continue;
        }
        let (expected, actual) = if let Some(base) = base {
            store.text(base)?;
            (
                acceptance_diff(store, base, expected).await?,
                acceptance_diff(store, base, actual).await?,
            )
        } else {
            // 新增文件的全部内容就是一个验收块。
            (store.text(expected)?, store.text(actual)?)
        };
        let added = |line: &str| base.is_none() || line.starts_with('>');
        let expected = expected.lines().collect::<Vec<_>>();
        let actual = actual.lines().collect::<Vec<_>>();
        let mut remaining = actual.as_slice();
        for block in expected.chunk_by(|a, b| added(a) == added(b)) {
            if added(block[0]) {
                let start = remaining
                    .windows(block.len())
                    .position(|w| w == block)
                    .ok_or_else(lost)?;
                remaining = &remaining[start + block.len()..];
            }
        }
    }
    Ok(())
}

/// 原有测试只能增补；对嵌在源码里的断言也拒绝明显的删除和跳过。
pub(super) fn protect_tests(store: &Store, change: &Patch, tester: bool) -> Result<()> {
    for (name, (before, after)) in change {
        let path = name.to_ascii_lowercase();
        let test = path.split('/').any(|s| {
            matches!(s, "tests" | "test" | "spec" | "__tests__")
                || s.starts_with("test_")
                || s.starts_with("test.")
                || s.contains(".test.")
                || s.contains("_test.")
                || s.contains(".spec.")
        });
        if after.is_none() && (tester || test) {
            return Err(error(format!("不得删除验收文件：{name}")));
        }
        let (Some(old), Some(new)) = (before, after) else {
            continue;
        };
        if old.link || new.link {
            return Err(error(format!("无法验证链接变更：{name}")));
        }
        let (Ok(old), Ok(new)) = (store.text(old), store.text(new)) else {
            if test || tester {
                return Err(error(format!("不能替换二进制验收文件：{name}")));
            }
            continue;
        };
        let mut lines = new.lines().map(str::trim);
        for line in old.lines().map(str::trim).filter(|l| !l.is_empty()) {
            let assertion = line.starts_with("assert")
                || line.starts_with("expect(")
                || line.starts_with("#[test]");
            if (test || assertion) && !lines.any(|l| l == line) {
                return Err(error(format!("不得删除或改写原有验收：{name}")));
            }
        }
        for skip in [
            "#[ignore",
            ".skip(",
            "@pytest.mark.skip",
            ".only(",
            "@Disabled",
        ] {
            if new.matches(skip).count() > old.matches(skip).count() {
                return Err(error(format!("不得跳过验收：{name}")));
            }
        }
    }
    Ok(())
}
