//! 仅在用户确认后提交本任务指定文件。只运行 Git plumbing，避免执行仓库过滤器与钩子。
use super::*;
use crate::tools::ToolCtx;
use crate::turbo::snapshot::{Patch, delta};
use crate::worktree::turbo::git_input;

pub(crate) struct Commit {
    task: Binding,
    head: String,
    patch: Patch,
    message: String,
}

impl Commit {
    pub async fn preview(
        cfg: &ResolvedConfig,
        task: &Binding,
        files: &[String],
        message: String,
    ) -> Result<Self> {
        if task.base.is_none() || files.is_empty() || message.trim().is_empty() {
            return Err(invalid());
        }
        let row = task.load(&cfg.home)?;
        let o = owner(&row)?;
        if !matches!(o.phase, Phase::Active | Phase::Claimed) {
            return Err(invalid());
        }
        verify(&row)?;
        let source = store(cfg, &row)?;
        let head = checked(&row.path, &["rev-parse", "HEAD^{commit}"]).await?;
        let base = checkout::committed(&row.path, &head, &source).await?;
        let mut patch = delta(&base, &source.capture(&row.path, Some(&base)).await?);
        let names: Vec<_> = files.iter().map(|f| o.scope.join(f)).collect();
        patch.retain(|p, _| names.iter().any(|n| n == Path::new(p)));
        if patch.len() != files.len()
            || patch.iter().any(|(p, (a, b))| {
                p.chars().any(char::is_control) || a.iter().chain(b).any(|blob| blob.link)
            })
        {
            return Err(invalid());
        }
        crate::turbo::workspace::authorize_config(cfg, &o.repo, &patch)?;
        Ok(Self {
            task: task.clone(),
            head,
            patch,
            message,
        })
    }

    pub fn question(&self, home: &Path) -> Result<String> {
        let row = self.task.load(home)?;
        Ok(format!(
            "允许在任务 {} 的本地分支 {} 上创建提交？不会推送或合并。\n{}\n{}",
            self.task.task,
            row.manifest.branch,
            self.message,
            self.patch.keys().cloned().collect::<Vec<_>>().join("\n")
        ))
    }

    pub async fn apply(self, ctx: &ToolCtx) -> Result<(String, String)> {
        let cfg = ctx.live_config();
        let initial = self.task.load(&cfg.home)?;
        let _lock = RepoGuard::acquire(&cfg.home, initial.repo()).await?;
        let row = self.task.load(&cfg.home)?;
        let o = owner(&row)?;
        if !matches!(o.phase, Phase::Active | Phase::Claimed) || !o.ref_intent {
            return Err(invalid());
        }
        verify(&row)?;
        let dir = &row.path;
        let reference = format!("refs/heads/{}", row.manifest.branch);
        let before = checked(dir, &["rev-parse", "HEAD^{tree}"]).await?;
        if checked(dir, &["rev-parse", "HEAD"]).await? != self.head
            || checked(dir, &["write-tree"]).await? != before
        {
            return Err(invalid());
        }
        crate::turbo::workspace::authorize(ctx, &o.repo, &self.patch)?;
        let objects = store(&cfg, &row)?;
        let mut records = Vec::new();
        for (p, (_, after)) in &self.patch {
            if objects.read(dir, p)?.as_ref() != after.as_ref() {
                return Err(invalid());
            }
            let (mode, oid) = if let Some(blob) = after {
                let out = git_input(
                    dir,
                    &["hash-object", "-w", "--no-filters", "--stdin"],
                    Some(&objects.bytes(blob)?),
                )
                .await?;
                if !out.success {
                    return Err(invalid());
                }
                (
                    if blob.mode & 0o111 != 0 {
                        "100755"
                    } else {
                        "100644"
                    },
                    String::from_utf8(out.stdout)
                        .map_err(|_| invalid())?
                        .trim()
                        .to_owned(),
                )
            } else {
                ("0", "0".repeat(self.head.len()))
            };
            records.extend_from_slice(format!("{mode} {oid}\t{p}\0").as_bytes());
        }
        // 用临时索引合成提交；签名、对象写入或引用条件更新失败时，保留原索引。
        let scratch = tempfile::tempdir_in(&objects.dir)?;
        let index_file = scratch.path().join("index");
        use crate::worktree::turbo::git_index;
        let index = Some(index_file.as_path());
        if !git_index(dir, &["read-tree", &self.head], None, index)
            .await?
            .success
            || !git_index(
                dir,
                &["update-index", "-z", "--index-info"],
                Some(&records),
                index,
            )
            .await?
            .success
        {
            return Err(invalid());
        }
        let result = git_index(dir, &["write-tree"], None, index).await?;
        if !result.success {
            return Err(invalid());
        }
        let tree = String::from_utf8(result.stdout)
            .map_err(|_| invalid())?
            .trim()
            .to_owned();
        let sha = checked(
            dir,
            &["commit-tree", &tree, "-p", &self.head, "-m", &self.message],
        )
        .await?;
        verify(&row)?;
        if checked(dir, &["write-tree"]).await? != before {
            return Err(invalid());
        }
        for (p, (_, after)) in &self.patch {
            if objects.read(dir, p)?.as_ref() != after.as_ref() {
                return Err(invalid());
            }
        }
        crate::turbo::workspace::authorize(ctx, &o.repo, &self.patch)?;
        checked(
            dir,
            &[
                "update-ref",
                "--no-deref",
                "-m",
                "moc-swarm: commit",
                &reference,
                &sha,
                &self.head,
            ],
        )
        .await?;
        if checked(dir, &["rev-parse", "HEAD"]).await? != sha {
            return Err(invalid());
        }
        checked(dir, &["read-tree", &sha]).await?;
        Ok((row.manifest.branch, sha))
    }
}
