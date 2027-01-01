//! 权限查询只看配置文件和已发布的快照。发布或执行时才允许加载完整配置。
use super::{CoreInner, invalid_params, to_rpc};
use crate::CoreError;
use crate::config::{
    ResolvedConfig, ResolvedSandboxConfig,
    policy::{PolicySnapshot, changed},
};
use crate::tools::ToolError;
use moc_i18n::t;
use moc_protocol::{
    RpcError, SessionPermission as Mode, SessionPermissionOptionsParams,
    SessionPermissionOptionsResult,
};
use parking_lot::RwLockReadGuard;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

struct View {
    sandbox: ResolvedSandboxConfig,
    snapshot: PolicySnapshot,
    limits: bool,
    generation: u64,
}

impl CoreInner {
    fn view(&self, cwd: &Path) -> Result<View, CoreError> {
        let generation = *self.policy_epoch.read();
        let base = self.config();
        let (sandbox, snapshot, limits) = base.preview_policy(cwd)?;
        let epoch = self.policy_epoch.read();
        if generation != *epoch
            || self
                .project_configs
                .read()
                .get(cwd)
                .is_some_and(|config| !config.policy.same_settings(&snapshot))
        {
            return Err(changed());
        }
        Ok(View {
            sandbox,
            snapshot,
            limits,
            generation,
        })
    }

    pub(super) fn opening_permission(&self, cwd: &Path, mode: Mode) -> Option<Mode> {
        self.permission_options(cwd, Some(mode)).ok()?.initial_mode
    }
    pub(crate) fn permission_options(
        &self,
        cwd: &Path,
        current: Option<Mode>,
    ) -> Result<SessionPermissionOptionsResult, CoreError> {
        let view = self.view(cwd)?;
        let config = self.config();
        let selected = current.unwrap_or(view.sandbox.default_mode);
        let mut initial_mode = None;
        let modes = moc_shared::sandbox::HOST_MODES
            .iter()
            .copied()
            .map(|mode| {
                let shell =
                    view.snapshot
                        .workspace_shell_status(&self.sandbox_support, mode, &config.home);
                let item = crate::sandbox::option(
                    &self.sandbox_support,
                    mode,
                    cwd,
                    &view.sandbox,
                    view.limits,
                    shell,
                );
                // 能力不足才改变初始选择。探针超时、配置错误或路径校验失败不能作为放宽权限的依据。
                if mode == selected
                    && !mode.is_unsandboxed()
                    && !item.available
                    && shell != Some(moc_protocol::ShellCheckStatus::Failed)
                {
                    let network = view.sandbox.shell_network();
                    let supported = match network {
                        crate::sandbox::ShellNetwork::Open => self.sandbox_support.supports(mode),
                        crate::sandbox::ShellNetwork::Off => {
                            self.sandbox_support.offline_modes.contains(&mode)
                        }
                        crate::sandbox::ShellNetwork::Loopback => {
                            self.sandbox_support.loopback_modes.contains(&mode)
                        }
                    };
                    if !supported
                        || matches!(
                            shell,
                            Some(
                                moc_protocol::ShellCheckStatus::IncompatibleMsys
                                    | moc_protocol::ShellCheckStatus::Incompatible
                            )
                        )
                    {
                        initial_mode = Some(Mode::Full);
                    }
                }
                item
            })
            .collect();
        Ok(SessionPermissionOptionsResult {
            version: view.snapshot.version(view.generation),
            current: selected,
            initial_mode,
            default_mode: view.sandbox.default_mode,
            modes,
        })
    }

    pub(super) async fn query_permissions(
        self: &Arc<Self>,
        params: SessionPermissionOptionsParams,
    ) -> Result<SessionPermissionOptionsResult, RpcError> {
        let (cwd, current) = match (params.session_id, params.cwd) {
            (Some(_), Some(_)) => {
                return Err(RpcError::of(moc_protocol::RpcErrorCode::InvalidParams));
            }
            (Some(id), None) => {
                let info = self.sessions.permission_info(&id).await.map_err(to_rpc)?;
                (PathBuf::from(info.cwd), Some(info.permission))
            }
            (None, dir) => (
                dir.map(PathBuf::from)
                    .unwrap_or_else(|| self.config().cwd.clone()),
                None,
            ),
        };
        let cwd = match cwd.canonicalize() {
            Ok(path) => path,
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && self
                        .config()
                        .user_home
                        .as_deref()
                        .is_some_and(|home| crate::paths::default_workspace(home) == cwd) =>
            {
                cwd
            }
            Err(error) => {
                return Err(invalid_params(
                    t!("core.err.cwd_invalid", error = error).into_owned(),
                ));
            }
        };
        #[cfg(windows)]
        {
            // 首次检查可能需要启动禁网探针，不能阻塞异步请求线程。
            let core = self.clone();
            moc_shared::task::spawn_blocking(move || core.permission_options(&cwd, current))
                .await
                .map_err(|_| RpcError::of(moc_protocol::RpcErrorCode::InternalError))?
                .map_err(to_rpc)
        }
        #[cfg(not(windows))]
        self.permission_options(&cwd, current).map_err(to_rpc)
    }

    pub(super) fn created_workspace_version(
        &self,
        cwd: &Path,
        previous: &str,
    ) -> Result<String, RpcError> {
        let view = self.view(cwd).map_err(to_rpc)?;
        let version = view.snapshot.version(view.generation);
        if view.snapshot.before_creation().version(view.generation) != previous {
            return Err(invalid_params(changed().to_string()));
        }
        Ok(version)
    }
    pub(super) fn select_permission(
        &self,
        cwd: &Path,
        requested: Option<Mode>,
        version: Option<&str>,
    ) -> Result<Mode, RpcError> {
        let options = self.permission_options(cwd, requested).map_err(to_rpc)?;
        if version.is_some_and(|v| v != options.version) {
            return Err(invalid_params(changed().to_string()));
        }
        let selected = options
            .modes
            .iter()
            .find(|item| item.mode == options.current);
        if !selected.is_some_and(|item| item.available) {
            let Some(selected) = selected else {
                return Err(invalid_params(
                    t!("core.err.permission_unavailable").into_owned(),
                ));
            };
            let available = options
                .modes
                .iter()
                .filter(|item| item.available && item.mode != Mode::Yolo)
                .map(|item| item.mode.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return Err(invalid_params(
                t!(
                    "core.err.permission_unsupported",
                    mode = options.current.as_str(),
                    reason = selected
                        .reason
                        .as_deref()
                        .unwrap_or(&t!("core.err.permission_unavailable")),
                    available = available
                )
                .into_owned(),
            ));
        }
        Ok(options.current)
    }

    pub(crate) fn check_session_policy(
        &self,
        config: &ResolvedConfig,
        mode: Mode,
    ) -> Result<(), CoreError> {
        let view = self.view(&config.cwd)?;
        if !config.policy.same_settings(&view.snapshot) {
            return Err(changed());
        }
        self.require_mode(config, mode)
    }

    fn require_mode(&self, config: &ResolvedConfig, mode: Mode) -> Result<(), CoreError> {
        let option = crate::sandbox::option(
            &self.sandbox_support,
            mode,
            &config.cwd,
            &config.sandbox,
            config.tools.bash.limits.enabled,
            if mode.is_unsandboxed() {
                None
            } else {
                config
                    .policy
                    .workspace_shell_status(&self.sandbox_support, mode, &config.home)
            },
        );
        if !option.available {
            let message = t!("core.err.permission_unavailable");
            return Err(CoreError::Config(match option.reason {
                Some(reason) => format!("{message}: {reason}"),
                None => message.into_owned(),
            }));
        }
        Ok(())
    }
}

/// 一次授权和启动共享的只读凭据；不能从模式名或缓存命中推导。
pub(crate) struct LaunchPolicy {
    pub reviews: parking_lot::Mutex<Vec<super::approval::Binding>>,
    core: Arc<CoreInner>,
    pub config: Arc<ResolvedConfig>,
    generation: u64,
    source: Mode,
    read_only: bool,
    #[cfg(windows)]
    shell: std::sync::OnceLock<crate::sandbox::windows::Bound>,
}

impl std::fmt::Debug for LaunchPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchPolicy")
            .field("generation", &self.generation)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

impl LaunchPolicy {
    #[cfg(windows)]
    pub(crate) fn bound_shell(&self) -> Result<crate::shell::ShellChoice, ToolError> {
        let configured = &self.config.tools.bash.shell;
        if self.shell.get().is_none() {
            let _ = self
                .shell
                .set(crate::sandbox::windows::Bound::new(configured)?);
        }
        self.shell.get().expect("Shell 已绑定").check(configured)
    }
    pub(crate) fn version(&self) -> String {
        self.config.policy.version(self.generation)
    }
    pub(crate) fn capture(ctx: &crate::tools::ToolCtx) -> Result<Arc<Self>, CoreError> {
        let generation = *ctx.core.policy_epoch.read();
        let source = if ctx.turbo.is_some() {
            &ctx.config.cwd
        } else {
            &ctx.cwd
        };
        let mut config = ctx.core.project_config(source)?;
        let view = ctx.core.view(source)?;
        if generation != view.generation || !config.policy.same_settings(&view.snapshot) {
            return Err(changed());
        }
        if config.policy != view.snapshot {
            let current = Arc::make_mut(&mut config);
            current.policy = view.snapshot;
            current.sandbox = view.sandbox;
        }
        let check = Arc::new(Self {
            reviews: Default::default(),
            core: ctx.core.clone(),
            config,
            generation,
            source: ctx.permission,
            read_only: ctx.read_only_sandbox(),
            #[cfg(windows)]
            shell: Default::default(),
        });
        check.validate(ctx.permission)?;
        Ok(check)
    }

    /// 只有本次持久化授权引起的配置发布能换发凭据，不能一并接受外部改动。
    pub(crate) fn after_save(
        &self,
        ctx: &crate::tools::ToolCtx,
        scope: moc_protocol::ConfigScope,
        field: &str,
        rule: crate::config::policy::Approval,
    ) -> Result<Arc<Self>, CoreError> {
        let updated = Self::capture(ctx)?;
        if updated.generation != self.generation + 1
            || !self
                .config
                .policy
                .approved_change(&updated.config.policy, scope, field, rule)
        {
            return Err(changed());
        }
        *updated.reviews.lock() = self.reviews.lock().clone();
        Ok(updated)
    }

    pub(crate) fn validate(&self, target: Mode) -> Result<(), CoreError> {
        let view = self.core.view(&self.config.cwd)?;
        if !self
            .reviews
            .lock()
            .iter()
            .all(super::approval::Binding::valid)
        {
            return Err(changed());
        }
        if self.generation != view.generation || self.config.policy != view.snapshot {
            return Err(changed());
        }
        #[cfg(windows)]
        if let Some(shell) = self.shell.get() {
            shell
                .check(&self.config.tools.bash.shell)
                .map_err(|_| changed())?;
        }
        self.core.require_mode(&self.config, self.source)?;
        if target.sandbox_mode() != self.source.sandbox_mode() {
            if self.read_only
                || !self.source.can_widen_to(target)
                || self.config.sandbox.on_denied == crate::config::OnDenied::Deny
                || (target == Mode::Full && !self.config.sandbox.allow_unsandboxed)
            {
                return Err(changed());
            }
            self.core.require_mode(&self.config, target)?;
        }
        Ok(())
    }

    pub(crate) fn begin(&self, mode: Mode) -> Result<RwLockReadGuard<'_, u64>, ToolError> {
        self.validate(mode).map_err(unavailable)?;
        let epoch = self.core.policy_epoch.read();
        if *epoch != self.generation {
            return Err(unavailable(changed()));
        }
        Ok(epoch)
    }
}

pub(crate) fn unavailable(error: CoreError) -> ToolError {
    ToolError::new(
        "E_SANDBOX_UNAVAILABLE",
        format!(
            "Execution policy unavailable: {error}. Ask the user to refresh the settings or select an available mode. Do not retry with elevated permissions."
        ),
    )
}
