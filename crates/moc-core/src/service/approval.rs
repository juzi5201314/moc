//! 执行审批只接管原本需要交互的权限申请。输入来源、等待和许可都由宿主管理。
mod evidence;
mod policy;
mod review;
#[cfg(test)]
mod tests;

use crate::{
    sandbox::{Access, ShellGrant},
    tools::ToolCtx,
};
use evidence::Script;
use moc_protocol::{
    ApprovalSummary, SessionAutonomy, SessionPermission,
    methods::{InputPart, PermissionRequestParams},
};
use parking_lot::Mutex;
pub(crate) use policy::Verdict;
use policy::verdict;
use std::{collections::VecDeque, path::PathBuf, sync::Arc};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Default)]
pub(crate) struct Call {
    pub summary: Arc<Mutex<Option<ApprovalSummary>>>,
    args: Arc<serde_json::Value>,
}
impl Call {
    pub fn bind(&mut self, args: &serde_json::Value) {
        self.args = Arc::new(args.clone());
    }
}

pub(crate) fn direct_text(input: &[InputPart]) -> Option<String> {
    let mut text = String::new();
    for part in input {
        if let InputPart::Text { text: part } = part {
            if text.len() + part.len() > 32768 {
                return None;
            }
            text.push_str(part);
            text.push('\n');
        }
    }
    (!text.trim().is_empty()).then_some(text)
}

#[derive(Default)]
pub(crate) struct Task {
    original: Option<String>,
    entry: Option<String>,
    origin: bool,
    changed: CancellationToken,
    recent: VecDeque<bool>,
}
impl Task {
    pub fn invalidate(&mut self) {
        self.changed.cancel();
        self.changed = CancellationToken::new();
    }
    pub fn start(&mut self, original: Option<String>, entry: Option<String>, origin: bool) {
        self.invalidate();
        self.recent.clear();
        self.origin = origin;
        self.original = original;
        self.entry = entry;
    }
    pub fn steer(&mut self, addition: Option<String>) {
        self.invalidate();
        if let (Some(original), Some(addition)) = (&mut self.original, addition)
            && original.len() + addition.len() < 32768
        {
            original.push_str("\n[Later user constraint]\n");
            original.push_str(&addition);
        } else {
            self.original = None;
        }
    }
    fn limited(&self) -> bool {
        (self.recent.len() >= 3 && self.recent.iter().rev().take(3).all(|d| *d))
            || self.recent.iter().filter(|d| **d).count() >= 10
    }
    fn record(&mut self, v: &Verdict) {
        if self.recent.len() == 50 {
            self.recent.pop_front();
        }
        self.recent.push_back(*v == Verdict::Deny);
    }
}

pub(crate) enum Scope<'a> {
    Dangerous,
    Paths(&'a [PathBuf], Access),
    Directories(&'a [ShellGrant]),
    Elevate(SessionPermission),
    Rerun(&'a crate::tools::bash::rerun::Failure),
}

#[derive(Clone)]
pub(crate) struct Binding {
    changed: CancellationToken,
    scripts: Vec<Arc<Script>>,
    targets: Vec<evidence::Target>,
}
impl Binding {
    pub fn valid(&self) -> bool {
        !self.changed.is_cancelled()
            && self.scripts.iter().all(|s| s.valid())
            && self.targets.iter().all(|p| p.valid())
    }
}

struct Waiting(Option<tokio::sync::mpsc::UnboundedSender<(bool, Instant)>>);
impl Waiting {
    fn start(ctx: &ToolCtx) -> Self {
        let obs = ctx.op.interaction_observer.clone();
        if let Some(tx) = &obs {
            let _ = tx.send((true, Instant::now()));
        }
        Self(obs)
    }
}
impl Drop for Waiting {
    fn drop(&mut self) {
        if let Some(tx) = &self.0 {
            let _ = tx.send((false, Instant::now()));
        }
    }
}

pub(crate) struct Review {
    config: Arc<crate::ResolvedConfig>,
    runtime: Arc<super::SessionRuntime>,
    root: String,
    unattended: bool,
    pub changed: CancellationToken,
    user: Option<String>,
    entry: Option<String>,
}
impl Review {
    pub async fn select(ctx: &ToolCtx, name: &str) -> Option<Self> {
        let config = ctx.core.config();
        if config.roles.approval == "none"
            || !ctx.op.capabilities.review_origin
            || ctx.catalog.evidence_reviewer()
        {
            return None;
        }
        let root = ctx.core.root_session_id(&ctx.session_id).await;
        let runtime = ctx.core.runtime(&root).await;
        let record = ctx.sessions.get(&root).await.ok()?;
        let state = record.state.lock().await;
        let unattended = state.session.autonomy == SessionAutonomy::Unattended;
        if !unattended
            && (ctx.permission.is_unsandboxed()
                || !matches!(name, "bash" | "read" | "grep" | "find" | "write" | "edit"))
        {
            return None;
        }
        let task = runtime.approval.lock();
        if !task.origin {
            return None;
        }
        Some(Self {
            config,
            root,
            runtime: runtime.clone(),
            unattended,
            changed: task.changed.clone(),
            user: task.original.clone(),
            entry: task.entry.clone(),
        })
    }
    pub fn valid(&self, ctx: &ToolCtx) -> bool {
        !self.changed.is_cancelled()
            && !ctx.cancel.is_cancelled()
            && !ctx.permission_epoch.changed.is_cancelled()
            && Arc::ptr_eq(&self.config, &ctx.core.config())
            && ctx
                .launch_policy()
                .is_some_and(|ticket| ticket.validate(ctx.permission).is_ok())
    }
    pub async fn decide(
        &self,
        ctx: &ToolCtx,
        params: &PermissionRequestParams,
        scope: Scope<'_>,
    ) -> Verdict {
        let _wait = Waiting::start(ctx);
        let start = Instant::now();
        let mut summary = ApprovalSummary {
            model: self.config.roles.approval.clone(),
            ..Default::default()
        };
        let decision = if !self.valid(ctx) {
            Verdict::Invalid
        } else if self.runtime.approval.lock().limited() {
            Verdict::Limit
        } else {
            tokio::select! {biased;
                _=ctx.cancel.cancelled()=>Verdict::Invalid,
                _=ctx.permission_epoch.changed.cancelled()=>Verdict::Invalid,
                _=self.changed.cancelled()=>Verdict::Invalid,
                result=tokio::time::timeout(std::time::Duration::from_secs(30),Box::pin(self.evaluate(ctx,params,scope,&mut summary)))=>result.unwrap_or(Verdict::Fallback("timeout")),
            }
        };
        let decision = if self.valid(ctx) {
            decision
        } else {
            Verdict::Invalid
        };
        summary.duration_ms = start.elapsed().as_millis() as u64;
        summary.verdict = match decision {
            Verdict::Allow => "allow",
            Verdict::AllowSession => "allow_session",
            Verdict::Deny => "deny",
            Verdict::Human => "human",
            Verdict::Limit => "limit",
            Verdict::Invalid => "invalidated",
            Verdict::Fallback(reason) => {
                summary.fallback = Some(reason.into());
                "inconclusive"
            }
            Verdict::Verify => unreachable!(),
        }
        .into();
        if !self.changed.is_cancelled() {
            self.runtime.approval.lock().record(&decision);
        }
        *ctx.op.approval.summary.lock() = Some(summary);
        decision
    }
}
