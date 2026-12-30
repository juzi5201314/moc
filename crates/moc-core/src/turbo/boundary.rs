//! 工具执行目录与配置来源分离。子会话只在本轮持有 Core 签发的目录能力。
use crate::sandbox::SandboxPolicy;
use crate::tools::{ToolCtx, ToolError};
use moc_protocol::SessionPermission;
use std::{path::PathBuf, sync::Arc};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[derive(Debug)]
pub(crate) struct Boundary {
    pub source: PathBuf,
    pub root: PathBuf,
    pub cwd: PathBuf,
    pub readonly: bool,
    pub slots: Arc<Semaphore>,
    pub cache: Option<PathBuf>,
}

impl Boundary {
    pub fn bind(self: &Arc<Self>, ctx: &mut ToolCtx) {
        ctx.cwd.clone_from(&self.cwd);
        ctx.permission = SessionPermission::WorkspaceOnly;
        ctx.sandbox_grants = Arc::default();
        ctx.call_grants = Default::default();
        ctx.authorized_paths.clear();
        ctx.approval = None;
        ctx.allow_agents = false;
        ctx.turbo = Some(self.clone());
    }

    pub fn restrict(&self, policy: &mut SandboxPolicy) {
        policy.mode = SessionPermission::WorkspaceOnly;
        policy.turbo = true;
        policy.workspace.clone_from(&self.root);
        policy.on_denied = crate::config::OnDenied::Deny;
        policy.allowed_dirs.clear();
        policy.worktree_write.clear();
        policy.grant_write.clear();
        policy.grant_read.clear();
        policy.shell.clear();
        policy.extra_write.clear();
        policy.overlay_home = false;
        policy.read_only = self.readonly;
        policy.read_only_target = None;
        for paths in [&mut policy.deny_read, &mut policy.deny_write] {
            if self.source != self.root {
                let mapped = paths
                    .iter()
                    .filter_map(|p| p.strip_prefix(&self.source).ok().map(|p| self.root.join(p)))
                    .collect::<Vec<_>>();
                paths.extend(mapped);
            }
        }
        policy.deny_write.push(self.root.join(".git"));
        policy.rebuild_resolved_roots();
        if !self.readonly
            && let Some(cache) = &self.cache
        {
            policy.add_worktree_write(cache.clone());
        }
    }

    pub async fn acquire(&self, ctx: &ToolCtx) -> Result<OwnedSemaphorePermit, ToolError> {
        self.wait(&ctx.cancel, &ctx.permission_epoch.changed).await
    }

    async fn wait(
        &self,
        cancel: &tokio_util::sync::CancellationToken,
        changed: &tokio_util::sync::CancellationToken,
    ) -> Result<OwnedSemaphorePermit, ToolError> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(ToolError::new("E_CANCELLED","Turbo cancelled")),
            _ = changed.cancelled() => Err(ToolError::permission_changed()),
            slot = self.slots.clone().acquire_owned() => slot.map_err(|_|ToolError::new("E_CANCELLED","Turbo stopped")),
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn installers_and_checks_share_a_cancellable_single_slot() {
    use tokio_util::sync::CancellationToken;
    let boundary = Boundary {
        source: Default::default(),
        root: Default::default(),
        cwd: Default::default(),
        readonly: false,
        slots: Arc::new(Semaphore::new(1)),
        cache: None,
    };
    let task = CancellationToken::new();
    let changed = CancellationToken::new();
    let author = task.child_token();
    let one = boundary.wait(&task, &changed).await.unwrap();
    let two = boundary.wait(&author, &changed);
    let check = boundary.wait(&task, &changed);
    tokio::pin!(two, check);
    assert!(futures_util::poll!(&mut two).is_pending());
    assert!(futures_util::poll!(&mut check).is_pending());
    author.cancel();
    assert!(two.await.is_err());
    assert!(futures_util::poll!(&mut check).is_pending());
    drop(one);
    drop(check.await.unwrap());
    assert_eq!(boundary.slots.available_permits(), 1);
}
