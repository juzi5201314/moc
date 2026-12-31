//! 整合不修改任务树，也不把某个任务的旧基线覆盖到另一个任务上。
use super::*;
use crate::tools::ToolCtx;
use crate::turbo::{delivery::Journal, snapshot::delta, workspace::authorize};

pub(crate) struct Batch {
    pub id: String,
    pub tasks: Vec<Binding>,
    store: Store,
    repo: Repo,
    before: Image,
    after: Image,
    frozen: Vec<Image>,
    evidence: Option<Evidence>,
    source_index: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Evidence {
    fingerprint: String,
    checks: Vec<(String, i32)>,
}

// 参与项先全部指向首项，最后才发布批次意图；直到所有结果都保存后才删除意图。
pub(crate) fn pending(home: &Path, row: &Registration) -> Result<bool> {
    let Some(id) = &owner(row)?.batch_key else {
        return Ok(false);
    };
    Ok(data(home, id).join("batch.json").try_exists()?)
}

#[derive(Serialize, Deserialize)]
struct Intent {
    id: String,
    tasks: Vec<Binding>,
    evidence: Evidence,
    claimed: bool,
}

fn task_row(home: &Path, task: &Binding) -> Result<Registration> {
    let row = task.load(home)?;
    if task.base.is_some()
        || task.verification
        || !matches!(owner(&row)?.phase, Phase::Active | Phase::Claimed)
        || task.retired(home)?
        || pending(home, &row)?
    {
        return Err(invalid());
    }
    verify(&row)?;
    Ok(row)
}

impl Batch {
    pub async fn compose(cfg: &ResolvedConfig, tasks: Vec<Binding>) -> Result<Self> {
        let first = task_row(&cfg.home, tasks.first().ok_or_else(invalid)?)?;
        let objects = store(cfg, &first)?;
        let repo = owner(&first)?.repo.clone();
        repo.recheck().await?;
        let source_index = index(&repo.root).await?;
        let before = objects.capture(&repo.root, None).await?;
        let mut after = before.clone();
        let mut frozen = Vec::with_capacity(tasks.len());
        for task in &tasks {
            let row = task_row(&cfg.home, task)?;
            let o = owner(&row)?;
            if o.repo.root != repo.root
                || o.repo.main != repo.main
                || o.binding.root != tasks[0].root
                || o.binding.swarm != tasks[0].swarm
            {
                return Err(invalid());
            }
            o.repo.recheck().await?;
            if index(&row.path).await? != o.index {
                return Err(CoreError::Session(
                    "任务索引已变化，不能按普通文件交付".into(),
                ));
            }
            let start: Image = load(&data(&cfg.home, &task.id).join("start.json"))?;
            let current = objects.capture(&row.path, Some(&start)).await?;
            let patch = delta(&start, &current);
            if row.path != first.path {
                let source = store(cfg, &row)?;
                for (base, _) in patch.values() {
                    if let Some(blob) = base {
                        objects.put(&source.bytes(blob)?, None)?;
                    }
                }
            }
            objects.apply(&mut after, &patch).await?;
            frozen.push(current);
        }
        Ok(Self {
            id: uuid::Uuid::new_v4().to_string(),
            tasks,
            store: objects,
            repo,
            before,
            after,
            frozen,
            evidence: None,
            source_index,
        })
    }

    pub async fn verify(&mut self, ctx: &ToolCtx, commands: &[String]) -> Result<()> {
        let cfg = ctx.live_config();
        self.evidence = None;
        ctx.core
            .check_session_policy(&cfg, moc_protocol::SessionPermission::WorkspaceOnly)?;
        authorize(ctx, &self.repo, &delta(&self.before, &self.after))?;
        let first = &self.tasks[0];
        let mut task = Binding::new(
            &first.root,
            &first.swarm,
            &format!("verify-{}", self.id),
            None,
        );
        task.verification = true;
        let row = prepare(&cfg, &task, Some((&self.store, &self.after))).await?;
        let outcome = async {
            let bound = boundary(&cfg, &row, false)?;
            let freeze = || async {
                super::verify(&row)?;
                if index(&row.path).await? != owner(&row)?.index {
                    return Err(invalid());
                }
                self.store.capture(&row.path, Some(&self.after)).await
            };
            if freeze().await? != self.after {
                return Err(invalid());
            }
            let checks =
                crate::turbo::verify::run_checks(ctx, &bound, &self.after, commands, 0, freeze)
                    .await?;
            if let Some(c) = checks.iter().find(|c| c.code != 0) {
                return Err(CoreError::Session(format!(
                    "验收命令失败（{}）：{}\n{}",
                    c.code, c.command, c.output
                )));
            }
            Ok(Evidence {
                fingerprint: fingerprint(&(&self.id, &self.tasks, &checks, &self.after))?,
                checks: checks.into_iter().map(|c| (c.command, c.code)).collect(),
            })
        }
        .await;
        let cleanup = close(&cfg.home, &task).await;
        let evidence = outcome?;
        cleanup?;
        self.evidence = Some(evidence);
        Ok(())
    }

    /// 调用方持群锁，off 与提交只有一个先发生。验证阶段未持此锁。
    pub async fn commit(&self, ctx: &ToolCtx) -> Result<()> {
        let evidence = self.evidence.clone().ok_or_else(invalid)?;
        let home = &ctx.config.home;
        let mut journal = Journal::new(delta(&self.before, &self.after));
        let paths = journal.paths(&self.repo)?;
        let _files =
            moc_shared::commit_lock::lock_commit_batch(paths.iter().map(|p| p.as_path())).await;
        let guard = RepoGuard::acquire(home, &self.repo.main).await?;
        self.repo.recheck().await?;
        if index(&self.repo.root).await? != self.source_index
            || self.store.dir.join("delivery.json").try_exists()?
            || self.store.dir.join("batch.json").try_exists()?
        {
            return Err(invalid());
        }
        for (task, image) in self.tasks.iter().zip(&self.frozen) {
            let row = task_row(home, task)?;
            if index(&row.path).await? != owner(&row)?.index
                || self.store.capture(&row.path, Some(image)).await? != *image
            {
                return Err(invalid());
            }
            persist(&data(home, &task.id).join("delivered.json"), image)?;
        }
        authorize(ctx, &self.repo, &journal.patch)?;
        let claimed = owner(&self.tasks[0].load(home)?)?.phase == Phase::Claimed;
        let intent = Intent {
            id: self.id.clone(),
            tasks: self.tasks.clone(),
            evidence,
            claimed,
        };
        for task in &self.tasks {
            let mut row = task_row(home, task)?;
            if (owner(&row)?.phase == Phase::Claimed) != claimed {
                return Err(invalid());
            }
            change(&mut row)?.batch_key = Some(self.tasks[0].id.clone());
            row.save(home, &guard)?;
        }
        persist(&self.store.dir.join("batch.json"), &intent)?;
        for task in &self.tasks {
            let mut row = task.load(home)?;
            change(&mut row)?.phase = Phase::Checking;
            row.save(home, &guard)?;
        }
        let outcome = async {
            journal
                .prepare(&self.store, &self.repo, &self.before)
                .await?;
            self.repo.recheck().await?;
            if index(&self.repo.root).await? != self.source_index {
                return Err(invalid());
            }
            authorize(ctx, &self.repo, &journal.patch)?;
            journal.write(&self.store, &self.repo)?;
            journal.finish(&self.store)
        }
        .await;
        let complete = Journal::recover(&self.store, &self.repo)?;
        finish(home, &guard, &self.store, &intent, complete)?;
        if complete { Ok(()) } else { outcome }
    }
}

fn finish(
    home: &Path,
    guard: &RepoGuard,
    objects: &Store,
    intent: &Intent,
    complete: bool,
) -> Result<()> {
    for task in &intent.tasks {
        let mut row = task.load(home)?;
        let o = change(&mut row)?;
        if complete {
            o.delivery = Some(intent.id.clone());
            o.checks = intent.evidence.checks.clone();
            o.evidence = Some(intent.evidence.fingerprint.clone());
            o.phase = Phase::Closing;
        } else {
            o.phase = if intent.claimed {
                Phase::Claimed
            } else {
                Phase::Active
            };
        }
        row.save(home, guard)?;
    }
    fs::remove_file(objects.dir.join("batch.json"))?;
    Ok(())
}

/// 从首项的私有登记恢复整批，在整批结果落盘前不得先回收其中某棵树。
pub(crate) async fn recover(cfg: &ResolvedConfig, row: &Registration) -> Result<()> {
    let file = data(&cfg.home, &row.manifest.id).join("batch.json");
    if !file.try_exists()? {
        return Ok(());
    }
    let objects = store(cfg, row)?;
    let intent: Intent = load(&file)?;
    if intent.tasks.first() != Some(&owner(row)?.binding) {
        return Err(invalid());
    }
    let complete = Journal::resume(&objects, &owner(row)?.repo, cfg).await?;
    let guard = RepoGuard::acquire(&cfg.home, row.repo()).await?;
    finish(&cfg.home, &guard, &objects, &intent, complete)
}

#[cfg(test)]
#[tokio::test]
async fn interrupted_batches_preserve_source_index_and_newer_edits() {
    use super::tests::{project, request};
    let (_temp, cfg) = project().await;
    let root = &cfg.cwd;
    let file = root.join("a");
    fs::write(root.join("user"), "staged").unwrap();
    checked(root, &["add", "user"]).await.unwrap();
    fs::write(root.join("user"), "working").unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();
    let before = checked(root, &["worktree", "list", "--porcelain"])
        .await
        .unwrap();
    for round in 0..2 {
        let a = request("author", false);
        let b = request("docs", false);
        let first = prepare(&cfg, &a, None).await.unwrap();
        let second = prepare(&cfg, &b, None).await.unwrap();
        for task in [&a, &b] {
            activate(&cfg.home, task, &task.task).await.unwrap();
        }
        let tasks = vec![a.clone(), b.clone()];
        let from = fs::read_to_string(&file).unwrap();
        fs::write(first.path.join("a"), format!("round-{round}\ntwo\nthree\n")).unwrap();
        fs::write(second.path.join("b"), format!("docs-{round}")).unwrap();
        fs::write(&file, "conflict\ntwo\nthree\n").unwrap();
        assert!(Batch::compose(&cfg, tasks.clone()).await.is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "conflict\ntwo\nthree\n");
        let user = format!("{}\ntwo\nuser-{round}\n", from.lines().next().unwrap());
        fs::write(&file, &user).unwrap();
        let batch = Batch::compose(&cfg, tasks.clone()).await.unwrap();
        let mut check = request("check", false);
        check.verification = true;
        let test = prepare(&cfg, &check, Some((&batch.store, &batch.after)))
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(test.path.join("a")).unwrap(),
            format!("round-{round}\ntwo\nuser-{round}\n")
        );
        close(&cfg.home, &check).await.unwrap();
        assert!(!test.path.exists());
        assert_eq!(fs::read_to_string(&file).unwrap(), user);
        for complete in [false, true] {
            let intent = Intent {
                id: batch.id.clone(),
                tasks: tasks.clone(),
                claimed: false,
                evidence: Evidence {
                    fingerprint: fingerprint(&batch.after).unwrap(),
                    checks: vec![("check".into(), 0)],
                },
            };
            let guard = RepoGuard::acquire(&cfg.home, &batch.repo.main)
                .await
                .unwrap();
            persist(&batch.store.dir.join("batch.json"), &intent).unwrap();
            for (task, image) in tasks.iter().zip(&batch.frozen) {
                persist(&data(&cfg.home, &task.id).join("delivered.json"), image).unwrap();
                let mut row = task.load(&cfg.home).unwrap();
                let o = change(&mut row).unwrap();
                o.batch_key = Some(a.id.clone());
                o.phase = Phase::Checking;
                row.save(&cfg.home, &guard).unwrap();
            }
            let mut journal = Journal::new(delta(&batch.before, &batch.after));
            journal
                .prepare(&batch.store, &batch.repo, &batch.before)
                .await
                .unwrap();
            journal.write(&batch.store, &batch.repo).unwrap();
            if complete {
                journal.finish(&batch.store).unwrap();
            }
            drop(guard);
            fs::write(&file, "new edit").unwrap();
            if !complete {
                assert!(recover(&cfg, &first).await.is_err());
                assert_eq!(fs::read_to_string(&file).unwrap(), "new edit");
                assert!(close(&cfg.home, &b).await.is_err());
                fs::write(&file, &user).unwrap();
            }
            recover(&cfg, &first).await.unwrap();
            recover(&cfg, &first).await.unwrap();
            if !complete {
                assert_eq!(
                    owner(&b.load(&cfg.home).unwrap()).unwrap().phase,
                    Phase::Active
                );
            }
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), "new edit");
        assert_eq!(
            fs::read_to_string(root.join("b")).unwrap(),
            format!("docs-{round}")
        );
        assert!(Batch::compose(&cfg, tasks).await.is_err());
        for task in [&a, &b] {
            close(&cfg.home, task).await.unwrap();
            let receipt: Receipt = load(&task.receipt(&cfg.home).unwrap()).unwrap();
            assert_eq!(receipt.delivery.as_deref(), Some(batch.id.as_str()));
            assert_eq!(receipt.checks[0].1, 0);
        }
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        assert_eq!(fs::read_to_string(root.join("user")).unwrap(), "working");
        assert_eq!(
            checked(root, &["worktree", "list", "--porcelain"])
                .await
                .unwrap(),
            before
        );
        fs::write(&file, "one\ntwo\nthree\n").unwrap();
    }
}
