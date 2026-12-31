//! 连接器注册与路由验证分开。Standard 可以在同一进程上等待路由、修改域名并重试。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;

use super::connector::{self, Connector, Registration};
use super::{
    Active, Approvals, Error, Gateway, Inner, Profile, Remote, Standard, Start, auth, probe,
};

impl Remote {
    pub(super) async fn start(&self, request: Start) -> Result<u64, Error> {
        self.launch(request, connector::executable(), |gate| async move {
            probe::verify(&gate.domain, &gate.challenge).await
        })
        .await
    }

    pub(super) async fn launch<F>(
        &self,
        request: Start,
        path: Option<PathBuf>,
        verify: impl Fn(Arc<Gateway>) -> F + Send + 'static,
    ) -> Result<u64, Error>
    where
        F: Future<Output = Result<(), Error>> + Send,
    {
        let mut inner = self.inner.lock().await;
        if self.shutdown.is_cancelled() || inner.active.is_some() {
            return Err(Error::Busy);
        }
        inner.installed = Some(path.is_some());
        self.changed();
        let path = path.ok_or(Error::Missing)?;
        let (token, route, lock) = match request {
            Start::Quick => (None, None, None),
            Start::Resume => {
                let lock = self.store.lock()?;
                inner.reload(&self.store)?;
                // 取锁后重新核对，避免恢复其他实例已停用或改过的配置。
                if inner.saved.auto_start.as_ref() != Some(&*self.cwd) {
                    return Err(Error::Busy);
                }
                let profile = inner.saved.standard.as_ref().ok_or(Error::Invalid)?;
                if inner.saved.scope.as_deref() != Some(&profile.fingerprint()) {
                    return Err(Error::Invalid);
                }
                if probe::domain(&profile.domain)? != profile.domain {
                    return Err(Error::Domain);
                }
                let route = Profile {
                    domain: profile.domain.clone(),
                    auto_start: true,
                };
                (Some(profile.token.clone()), Some(route), Some(lock))
            }
            Start::Standard {
                domain,
                token,
                auto_start,
            } => {
                let route = domain
                    .as_deref()
                    .map(probe::domain)
                    .transpose()?
                    .map(|domain| Profile { domain, auto_start });
                let lock = self.store.lock()?;
                inner.reload(&self.store)?;
                let token = token
                    .or_else(|| inner.profile().map(|s| s.token.clone()))
                    .ok_or(Error::Token)?;
                (Some(token), route, Some(lock))
            }
        };
        if let Some(token) = &token
            && (token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()))
        {
            return Err(Error::Token);
        }
        let connector = Connector {
            path,
            origin_url: self.origin_url(),
            token,
        };
        inner.sequence += 1;
        let id = inner.sequence;
        let stop = self.shutdown.child_token();
        inner.active = Some(Active {
            id,
            stop: stop.clone(),
            route: None,
            submit: None,
            gateway: None,
            url: None,
            access: auth::Access::default(),
            approvals: Approvals::tunnel(&self.changes),
            standard_lock: lock,
        });
        inner.error = None;
        self.changed();
        let remote = self.clone();
        moc_shared::task::spawn(async move {
            let result = connector
                .run(stop.clone(), async |registration| {
                    remote.publish(id, registration, route, verify).await?;
                    loop {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        remote.expire(id).await;
                    }
                })
                .await;
            stop.cancel();
            let mut inner = remote.inner.lock().await;
            if inner.active.as_ref().is_some_and(|a| a.id == id) {
                inner.active = None;
                inner.error = result.err();
                remote.changed();
            }
        });
        Ok(id)
    }

    pub(super) async fn verify_standard(
        &self,
        id: u64,
        domain: &str,
        auto_start: bool,
    ) -> Result<(), Error> {
        let route = Profile {
            domain: probe::domain(domain)?,
            auto_start,
        };
        let mut inner = self.inner.lock().await;
        let active = inner.current(id)?;
        // 每轮只接受一次提交，其他标签页不能替换正在验证的域名。
        let submit = active.submit.take().ok_or(Error::Busy)?;
        submit.send(route.clone()).map_err(|_| Error::Busy)?;
        active.route = Some(route);
        inner.error = None;
        self.changed();
        Ok(())
    }

    async fn wait_route(&self, id: u64, error: Option<Error>) -> Result<Profile, Error> {
        let (submit, receive) = oneshot::channel();
        {
            let mut inner = self.inner.lock().await;
            let active = inner.current(id)?;
            active.gateway = None;
            active.submit = Some(submit);
            inner.error = error;
            self.changed();
        }
        receive.await.map_err(|_| Error::Busy)
    }

    async fn publish<F>(
        &self,
        id: u64,
        registration: Registration,
        route: Option<Profile>,
        verify: impl Fn(Arc<Gateway>) -> F,
    ) -> Result<(), Error>
    where
        F: Future<Output = Result<(), Error>>,
    {
        let (token, mut target) = match registration {
            Registration::Quick { domain } => (
                None,
                Profile {
                    domain,
                    auto_start: false,
                },
            ),
            Registration::Standard { token } => {
                let target = match route {
                    Some(route) => route,
                    None => self.wait_route(id, None).await?,
                };
                (Some(token), target)
            }
        };
        loop {
            let gate = Gateway::new(target.domain.clone());
            {
                let mut inner = self.inner.lock().await;
                let active = inner.current(id)?;
                active.gateway = Some(gate.clone());
                if active.standard() && active.route.is_none() {
                    active.route = Some(target.clone());
                    self.changed();
                }
            }
            // 回源请求本身要进入同一监听器，等待期间不能持有状态锁。
            let result = verify(gate).await;
            let mut inner = self.inner.lock().await;
            inner.current(id)?;
            if let Some(token) = &token {
                if let Err(error) =
                    result.and_then(|()| self.save_route(&mut inner, &target, token))
                {
                    drop(inner);
                    target = self.wait_route(id, Some(error)).await?;
                    continue;
                }
            } else {
                result?;
            }
            let active = inner.current(id)?;
            active.route = None;
            active.url = Some(format!("https://{}/", target.domain));
            self.changed();
            return Ok(());
        }
    }

    fn save_route(&self, inner: &mut Inner, route: &Profile, token: &str) -> Result<(), Error> {
        // 验证失败或中途取消时，保留上一次可用的配置和设备授权。
        let profile = Standard {
            domain: route.domain.clone(),
            token: token.to_owned(),
        };
        let remember = route.auto_start || inner.saved.standard.as_ref() == Some(&profile);
        let mut saved = inner.saved.configure(&profile, remember);
        saved.auto_start = route.auto_start.then(|| (*self.cwd).clone());
        if saved != inner.saved {
            self.store.save(&saved)?;
        }
        inner.saved = saved;
        inner.memory = (!remember).then_some(profile);
        Ok(())
    }
}
