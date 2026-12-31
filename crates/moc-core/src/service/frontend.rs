//! 本机前端的可信上下文。控制连接注销只撤权，不清除运行中会话的环境。
use super::{Core, CoreInner};
use crate::config::ResolvedConfig;
use moc_shared::environment::{self, Environment};
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};

pub(crate) struct Registration {
    pub environment: Arc<Environment>,
    pub kind: &'static str,
    pub active: AtomicBool,
}

#[derive(Default)]
pub(crate) struct Frontends {
    configs: RwLock<HashMap<u64, (Weak<Environment>, Arc<ResolvedConfig>)>>,
    pub absent: AtomicBool,
    pub resumed: tokio::sync::Notify,
    pub lifecycle: parking_lot::Mutex<(usize, bool)>,
}

impl Core {
    /// 仅由本机登记握手调用。每个入口只拿到共享内核的轻量视图。
    pub fn register_frontend(
        &self,
        environment: Arc<Environment>,
        kind: &'static str,
    ) -> anyhow::Result<Arc<Self>> {
        let mut boot = self.inner.boot.clone();
        boot.cwd = environment.cwd.clone();
        let mut config =
            environment::scope(Some(environment.clone()), || ResolvedConfig::load(&boot))?;
        if let Some(dir) = boot.session_dir {
            config.session.dir = dir;
        }
        anyhow::ensure!(
            config.session.dir == self.inner.config.read().session.dir,
            "会话目录已变化，请退出旧实例后重试"
        );
        let mut configs = self.inner.frontends.configs.write();
        configs.retain(|_, (env, _)| env.strong_count() != 0);
        configs.insert(
            environment.id,
            (Arc::downgrade(&environment), Arc::new(config)),
        );
        let mut lifecycle = self.inner.frontends.lifecycle.lock();
        anyhow::ensure!(!lifecycle.1, "Core 正在重启");
        lifecycle.0 += 1;
        Ok(Arc::new(Self {
            inner: self.inner.clone(),
            frontend: Some(Arc::new(Registration {
                environment,
                kind,
                active: AtomicBool::new(true),
            })),
        }))
    }

    pub fn revoke_frontend(&self) {
        if self
            .frontend
            .as_ref()
            .is_some_and(|reg| reg.active.swap(false, Ordering::AcqRel))
        {
            self.inner.frontends.lifecycle.lock().0 -= 1;
        }
    }

    pub fn set_absent(&self, absent: bool) {
        self.inner.frontends.absent.store(absent, Ordering::Release);
        if !absent {
            self.inner.frontends.resumed.notify_waiters();
        }
    }

    pub(super) fn request_environment(&self, sid: Option<&str>) -> Option<Arc<Environment>> {
        let reg = self.frontend.as_ref()?;
        sid.and_then(|id| self.inner.sessions.get_loaded(id))
            .and_then(|record| record.environment.read().clone())
            .or_else(|| Some(reg.environment.clone()))
    }
}

impl CoreInner {
    pub(super) fn scoped_config(&self) -> Option<Arc<ResolvedConfig>> {
        let env = environment::current()?;
        self.frontends
            .configs
            .read()
            .get(&env.id)
            .map(|(_, c)| c.clone())
    }

    pub(crate) fn absent(&self) -> bool {
        self.frontends.absent.load(Ordering::Acquire)
    }
    pub(crate) async fn wait_for_frontend(&self) -> bool {
        loop {
            let resumed = self.frontends.resumed.notified();
            if !self.absent() {
                return !self.shutdown.is_cancelled();
            }
            tokio::select! {
                _ = self.shutdown.cancelled() => return false,
                _ = resumed => (),
            }
        }
    }
}
