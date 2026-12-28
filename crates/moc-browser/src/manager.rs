//! 进程级浏览器实例管理器：
//! - 按有效启动配置（`LaunchKey`）懒启动并复用托管 Chromium 实例（或附加外部 `cdp_url`），
//!   同配置项目共享单进程，项目级覆盖（`ephemeral`、`headless`、`executable`、`cdp_url`、`deny_domains`）互不干扰；
//! - `TargetRouter` 在浏览器级开启 `Target.setAutoAttach(waitForDebuggerOnStart: true)`，
//!   在页面自建 popup / `noopener` 窗口 / worker 执行前安装 `Fetch.enable` 安全守卫；
//! - 持久化 Profile 通过同进程生命周期锁与跨进程文件锁（`fs4`）保证重置与启动零竞争；
//! - 空闲看门狗自动退出、主进程退出强制回收、支持配置热更新与安全重置 Profile。

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use parking_lot::RwLock;
use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast, oneshot};

use crate::cdp::CdpClient;
use crate::discovery::{
    BrowserOrigin, resolve_executable, wsl_to_windows_path, wsl_windows_profile_dir,
};
use crate::guard::{UrlGuard, is_cloud_metadata_ip};
use crate::page_session::{BrowserSession, ScreencastSubscription};
use crate::transport::CdpTransport;
use crate::{BrowserConfig, BrowserError, BrowserStateSnapshot, ManagerEvent, ProfileMode};

mod startup;
/// `open_new_tab` 通过 `TargetRouter` 串行创建页签并精确认领 auto-attach 会话的回调类型。
pub(crate) type TabCreateFn = Arc<
    dyn Fn(Value) -> BoxFuture<'static, Result<(String, String, bool), BrowserError>> + Send + Sync,
>;

type AttachWaiterMap = HashMap<String, oneshot::Sender<(String, bool)>>;

/// 跨进程持久化 Profile 文件锁守卫：锁文件放在目标 Profile 目录之外的同级隐藏文件，
/// 避免 `remove_dir_all` 在 Windows 上共享冲突或在 Unix 上删除 inode 破坏锁语义。
struct ProfileFileLock {
    file: File,
}

impl ProfileFileLock {
    fn lock_path_for(profile_dir: &Path) -> PathBuf {
        let name = profile_dir
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty())
            .unwrap_or("browser-profile");
        match profile_dir.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(format!(".{name}.lock")),
            _ => PathBuf::from(format!(".{name}.lock")),
        }
    }

    fn open_lock_file(profile_dir: &Path) -> Result<File, BrowserError> {
        let lock_path = Self::lock_path_for(profile_dir);
        if let Some(parent) = lock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)?;
        Ok(file)
    }

    /// 获取非阻塞共享锁（表示本进程有浏览器正在使用该持久化 Profile）。
    fn try_shared(profile_dir: &Path) -> Result<Self, BrowserError> {
        let file = Self::open_lock_file(profile_dir)?;
        match fs4::FileExt::try_lock_shared(&file) {
            Ok(()) => Ok(Self { file }),
            Err(fs4::TryLockError::WouldBlock) => Err(BrowserError::Busy(
                "browser profile is currently being reset by another moc process".into(),
            )),
            Err(fs4::TryLockError::Error(err)) => Err(BrowserError::Io(err)),
        }
    }

    /// 获取非阻塞排他锁（仅在没有任何其他 `moc` 进程持有该 Profile 时允许重置删除）。
    fn try_exclusive(profile_dir: &Path) -> Result<Self, BrowserError> {
        let file = Self::open_lock_file(profile_dir)?;
        match fs4::FileExt::try_lock(&file) {
            Ok(()) => Ok(Self { file }),
            Err(fs4::TryLockError::WouldBlock) => Err(BrowserError::Busy(
                "browser profile is currently in use by another moc process; close it before resetting"
                    .into(),
            )),
            Err(fs4::TryLockError::Error(err)) => Err(BrowserError::Io(err)),
        }
    }
}

impl Drop for ProfileFileLock {
    fn drop(&mut self) {
        let _ = fs4::FileExt::unlock(&self.file);
    }
}

/// 决定是否可共享同一 Chromium 进程的启动配置指纹。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct LaunchKey {
    executable: String,
    cdp_url: String,
    proxy: Option<moc_network::Route>,
    headless: bool,
    profile_mode: ProfileMode,
    profile_dir: PathBuf,
}

impl LaunchKey {
    fn from_config(cfg: &BrowserConfig) -> Self {
        let cdp_url = cfg.cdp_url.trim().to_owned();
        let executable = if cdp_url.is_empty() {
            cfg.executable.trim().to_owned()
        } else {
            String::new()
        };
        Self {
            executable,
            proxy: cdp_url.is_empty().then(|| cfg.proxy.clone()),
            cdp_url,
            headless: cfg.headless,
            profile_mode: cfg.profile_mode,
            profile_dir: cfg.profile_dir.clone(),
        }
    }

    /// 是否挂载宿主持久化 Profile 目录（外部 `cdp_url` 与 `ephemeral` 模式不占用宿主持久化目录）。
    fn uses_persistent_profile(&self) -> bool {
        self.cdp_url.is_empty() && self.profile_mode == ProfileMode::Persistent
    }
}

struct EarlyAttach {
    cdp_session_id: String,
    target_id: String,
    target_type: String,
    opener_id: Option<String>,
    opener_frame_id: Option<String>,
    ctx_id: Option<String>,
    url: String,
    title: String,
    waiting: bool,
}

#[derive(Default)]
struct CreateClaimState {
    creating: bool,
    early: HashMap<String, EarlyAttach>,
    waiters: AttachWaiterMap,
}

/// 保证 `Target.createTarget` 即使失败或被取消 drop，也能复位 `creating` 并将飞行期间暂存的
/// 并发无主弹窗立即交回 `route_attached_target`，杜绝永久暂停或状态泄漏。
struct CreatingResetGuard {
    active: bool,
    claim_state: Arc<parking_lot::Mutex<CreateClaimState>>,
    cdp: CdpClient,
    sessions: Arc<parking_lot::Mutex<Vec<Weak<BrowserSession>>>>,
    shared_guarded: Arc<parking_lot::Mutex<HashSet<String>>>,
    is_external_cdp: bool,
}

struct CreateFinishOutcome {
    claimed: Option<EarlyAttach>,
    waiter_rx: Option<oneshot::Receiver<(String, bool)>>,
    leftover: Vec<EarlyAttach>,
}

impl CreatingResetGuard {
    fn finish_and_take_leftover(mut self, created_target_id: Option<&str>) -> CreateFinishOutcome {
        self.active = false;
        let mut guard = self.claim_state.lock();
        guard.creating = false;
        let claimed = created_target_id.and_then(|tid| guard.early.remove(tid));
        let leftover: Vec<EarlyAttach> = guard.early.drain().map(|(_, v)| v).collect();
        let waiter_rx = match (created_target_id, &claimed) {
            (Some(tid), None) => {
                let (tx, rx) = oneshot::channel();
                guard.waiters.insert(tid.to_owned(), tx);
                Some(rx)
            }
            _ => None,
        };
        CreateFinishOutcome {
            claimed,
            waiter_rx,
            leftover,
        }
    }
}

impl Drop for CreatingResetGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let leftover: Vec<EarlyAttach> = {
            let mut guard = self.claim_state.lock();
            guard.creating = false;
            guard.early.drain().map(|(_, v)| v).collect()
        };
        if leftover.is_empty() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        for item in leftover {
            let cdp = self.cdp.clone();
            let sessions = Arc::clone(&self.sessions);
            let shared = Arc::clone(&self.shared_guarded);
            let is_external = self.is_external_cdp;
            handle.spawn(async move {
                route_attached_target(cdp, &sessions, &shared, is_external, item).await;
            });
        }
    }
}

/// 浏览器级 Target 路由器：处理 browser-level `Target.setAutoAttach` 事件，
/// 将页面自建 popup / `noopener` 窗口 / 子 target 在放行前精确路由至所属 `BrowserSession`，
/// 并对多会话共享子 target 与外部 CDP 运行期新建无主 target 施加联合 `UrlGuard` 拦截。
struct TargetRouter {
    cdp: CdpClient,
    is_external_cdp: bool,
    sessions: Arc<parking_lot::Mutex<Vec<Weak<BrowserSession>>>>,
    create_lock: Arc<Mutex<()>>,
    claim_state: Arc<parking_lot::Mutex<CreateClaimState>>,
    auto_attach_enabled: Arc<AtomicBool>,
    shared_guarded_sessions: Arc<parking_lot::Mutex<HashSet<String>>>,
    task: parking_lot::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl TargetRouter {
    fn start(cdp: CdpClient, is_external_cdp: bool) -> Arc<Self> {
        let sessions: Arc<parking_lot::Mutex<Vec<Weak<BrowserSession>>>> =
            Arc::new(parking_lot::Mutex::new(Vec::new()));
        let create_lock = Arc::new(Mutex::new(()));
        let claim_state = Arc::new(parking_lot::Mutex::new(CreateClaimState::default()));
        let auto_attach_enabled = Arc::new(AtomicBool::new(false));
        let shared_guarded_sessions: Arc<parking_lot::Mutex<HashSet<String>>> =
            Arc::new(parking_lot::Mutex::new(HashSet::new()));

        let mut rx = cdp.subscribe_reliable_control();
        let task_cdp = cdp.clone();
        let task_sessions = Arc::clone(&sessions);
        let task_claim = Arc::clone(&claim_state);
        let task_shared = Arc::clone(&shared_guarded_sessions);

        let task = tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                if let Some(sid) = ev.session_id.as_deref() {
                    if !task_shared.lock().contains(sid) {
                        continue;
                    }
                    match ev.method.as_str() {
                        "Fetch.requestPaused" => {
                            let Some(request_id) = ev
                                .params
                                .get("requestId")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                            else {
                                continue;
                            };
                            let req_url = ev
                                .params
                                .pointer("/request/url")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            let guards = collect_persistent_guards(&task_sessions);
                            let cdp_req = task_cdp.clone();
                            let sid_owned = sid.to_owned();
                            tokio::spawn(async move {
                                let allowed = check_url_with_guards(&guards, &req_url).await;
                                if allowed {
                                    let _ = cdp_req
                                        .call_session(
                                            &sid_owned,
                                            "Fetch.continueRequest",
                                            json!({"requestId": request_id}),
                                        )
                                        .await;
                                } else {
                                    let _ = cdp_req
                                        .call_session(
                                            &sid_owned,
                                            "Fetch.failRequest",
                                            json!({
                                                "requestId": request_id,
                                                "errorReason": "BlockedByClient",
                                            }),
                                        )
                                        .await;
                                }
                            });
                        }
                        "Network.responseReceived" => {
                            let remote_ip = ev
                                .params
                                .pointer("/response/remoteIPAddress")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            let stripped = remote_ip
                                .strip_prefix('[')
                                .and_then(|s| s.strip_suffix(']'))
                                .unwrap_or(remote_ip);
                            if let Ok(ip) = stripped.parse::<IpAddr>()
                                && is_cloud_metadata_ip(ip)
                            {
                                let resp_url = ev
                                    .params
                                    .pointer("/response/url")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default();
                                if let Ok(parsed) = reqwest::Url::parse(resp_url)
                                    && let Some(host) = parsed.host_str()
                                {
                                    for guard in collect_persistent_guards(&task_sessions) {
                                        guard.read().block_metadata_host(host);
                                    }
                                }
                                let cdp_abort = task_cdp.clone();
                                let sid_owned = sid.to_owned();
                                tokio::spawn(async move {
                                    let _ = cdp_abort
                                        .call_session_timeout(
                                            &sid_owned,
                                            "Runtime.terminateExecution",
                                            json!({}),
                                            Duration::from_millis(1500),
                                        )
                                        .await;
                                    let _ = cdp_abort
                                        .call_session_timeout(
                                            &sid_owned,
                                            "Page.stopLoading",
                                            json!({}),
                                            Duration::from_millis(1500),
                                        )
                                        .await;
                                });
                            }
                        }
                        "Target.attachedToTarget" => {
                            // 共享受管 page/iframe 内部派生的嵌套 OOPIF iframe 与 dedicated worker
                            // 经由父 session 上报 Target.attachedToTarget：必须同样纳入联合守卫再放行。
                            let Some(child_sid) = ev
                                .params
                                .get("sessionId")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                            else {
                                continue;
                            };
                            let target_info =
                                ev.params.get("targetInfo").cloned().unwrap_or(Value::Null);
                            let child_target_id = target_info
                                .get("targetId")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            let child_type = target_info
                                .get("type")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            let child_url = target_info
                                .get("url")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            let child_waiting = ev
                                .params
                                .get("waitingForDebugger")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let cdp_child = task_cdp.clone();
                            let sessions_child = Arc::clone(&task_sessions);
                            let shared_child = Arc::clone(&task_shared);
                            tokio::spawn(async move {
                                if child_type == "page"
                                    && !child_target_id.is_empty()
                                    && !child_url.is_empty()
                                {
                                    let guards = collect_persistent_guards(&sessions_child);
                                    if !check_url_with_guards(&guards, &child_url).await {
                                        let _ = cdp_child
                                            .call(
                                                "Target.closeTarget",
                                                json!({"targetId": child_target_id}),
                                            )
                                            .await;
                                        return;
                                    }
                                }
                                adopt_shared_guarded_target(
                                    &cdp_child,
                                    &shared_child,
                                    &child_sid,
                                    &child_target_id,
                                    &child_type,
                                    child_waiting,
                                )
                                .await;
                            });
                        }
                        "Target.detachedFromTarget" => {
                            if let Some(child_sid) =
                                ev.params.get("sessionId").and_then(Value::as_str)
                            {
                                task_shared.lock().remove(child_sid);
                            }
                        }
                        _ => {}
                    }
                    continue;
                }

                match ev.method.as_str() {
                    "Target.detachedFromTarget" => {
                        if let Some(sid) = ev.params.get("sessionId").and_then(Value::as_str) {
                            task_shared.lock().remove(sid);
                        }
                    }
                    "Target.attachedToTarget" => {
                        let Some(child_sid) = ev
                            .params
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                        else {
                            continue;
                        };
                        let target_info =
                            ev.params.get("targetInfo").cloned().unwrap_or(Value::Null);
                        let target_id = target_info
                            .get("targetId")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let target_type = target_info
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let opener_id = target_info
                            .get("openerId")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        let opener_frame_id = target_info
                            .get("openerFrameId")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        let ctx_id = target_info
                            .get("browserContextId")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        let url = target_info
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let title = target_info
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let waiting = ev
                            .params
                            .get("waitingForDebugger")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);

                        let item = EarlyAttach {
                            cdp_session_id: child_sid,
                            target_id,
                            target_type,
                            opener_id,
                            opener_frame_id,
                            ctx_id,
                            url,
                            title,
                            waiting,
                        };

                        // 单锁原子判定：命中显式 waiter、或正处于串行 createTarget 飞行窗口的空白页签，
                        // 均不走定时猜测，其余事件立即派发路由。
                        let action = {
                            let mut claim = task_claim.lock();
                            if !item.target_id.is_empty()
                                && let Some(tx) = claim.waiters.remove(&item.target_id)
                            {
                                Ok(Some((
                                    tx,
                                    item.target_id,
                                    item.cdp_session_id,
                                    item.waiting,
                                )))
                            } else if claim.creating
                                && item.target_type == "page"
                                && item.opener_id.is_none()
                                && !item.target_id.is_empty()
                                && (item.url.is_empty()
                                    || item.url.eq_ignore_ascii_case("about:blank"))
                            {
                                claim.early.insert(item.target_id.clone(), item);
                                Ok(None)
                            } else {
                                Err(item)
                            }
                        };

                        match action {
                            Ok(Some((tx, tid, sid, waiting))) => {
                                // 若调用方在等待 waiter_rx 期间已被取消 drop，关闭该孤儿空白页签防止悬空暂停。
                                if tx.send((sid.clone(), waiting)).is_err() {
                                    let close_cdp = task_cdp.clone();
                                    tokio::spawn(async move {
                                        if !tid.is_empty() {
                                            let _ = close_cdp
                                                .call(
                                                    "Target.closeTarget",
                                                    json!({"targetId": tid}),
                                                )
                                                .await;
                                        } else {
                                            resume_and_detach(&close_cdp, &sid, waiting).await;
                                        }
                                    });
                                }
                            }
                            Ok(None) => {}
                            Err(item) => {
                                let route_cdp = task_cdp.clone();
                                let route_sessions = Arc::clone(&task_sessions);
                                let route_shared = Arc::clone(&task_shared);
                                tokio::spawn(async move {
                                    route_attached_target(
                                        route_cdp,
                                        &route_sessions,
                                        &route_shared,
                                        is_external_cdp,
                                        item,
                                    )
                                    .await;
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
        });

        Arc::new(Self {
            cdp,
            is_external_cdp,
            sessions,
            create_lock,
            claim_state,
            auto_attach_enabled,
            shared_guarded_sessions,
            task: parking_lot::Mutex::new(Some(task)),
        })
    }

    fn set_auto_attach_enabled(&self, enabled: bool) {
        self.auto_attach_enabled.store(enabled, Ordering::Release);
    }

    fn register_session(&self, session: &Arc<BrowserSession>) {
        let mut guard = self.sessions.lock();
        guard.retain(|w| w.strong_count() > 0);
        guard.push(Arc::downgrade(session));
    }

    fn shutdown(&self) {
        if let Some(task) = self.task.lock().take() {
            task.abort();
        }
        self.shared_guarded_sessions.lock().clear();
    }

    /// 返回串行化 `Target.createTarget` 并无竞态认领 auto-attach 会话的回调。
    fn tab_creator(self: &Arc<Self>) -> TabCreateFn {
        let cdp = self.cdp.clone();
        let create_lock = Arc::clone(&self.create_lock);
        let claim_state = Arc::clone(&self.claim_state);
        let auto_attach_enabled = Arc::clone(&self.auto_attach_enabled);
        let sessions = Arc::clone(&self.sessions);
        let shared_guarded = Arc::clone(&self.shared_guarded_sessions);
        let is_external_cdp = self.is_external_cdp;

        Arc::new(move |create_params: Value| {
            let cdp = cdp.clone();
            let create_lock = Arc::clone(&create_lock);
            let claim_state = Arc::clone(&claim_state);
            let auto_attach_enabled = Arc::clone(&auto_attach_enabled);
            let sessions = Arc::clone(&sessions);
            let shared_guarded = Arc::clone(&shared_guarded);
            Box::pin(async move {
                let _create_guard = create_lock.lock().await;
                let auto_attach = auto_attach_enabled.load(Ordering::Acquire);
                let reset_guard = if auto_attach {
                    claim_state.lock().creating = true;
                    Some(CreatingResetGuard {
                        active: true,
                        claim_state: Arc::clone(&claim_state),
                        cdp: cdp.clone(),
                        sessions: Arc::clone(&sessions),
                        shared_guarded: Arc::clone(&shared_guarded),
                        is_external_cdp,
                    })
                } else {
                    None
                };

                let created = cdp.call("Target.createTarget", create_params).await?;
                let target_id = created
                    .get("targetId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BrowserError::Cdp {
                        code: -32000,
                        message: "Target.createTarget missing targetId".into(),
                    })?
                    .to_owned();

                if let Some(guard) = reset_guard {
                    let CreateFinishOutcome {
                        claimed,
                        waiter_rx,
                        leftover,
                    } = guard.finish_and_take_leftover(Some(&target_id));
                    for extra in leftover {
                        let route_cdp = cdp.clone();
                        let route_sessions = Arc::clone(&sessions);
                        let route_shared = Arc::clone(&shared_guarded);
                        tokio::spawn(async move {
                            route_attached_target(
                                route_cdp,
                                &route_sessions,
                                &route_shared,
                                is_external_cdp,
                                extra,
                            )
                            .await;
                        });
                    }
                    if let Some(entry) = claimed {
                        return Ok((target_id, entry.cdp_session_id, entry.waiting));
                    }
                    if let Some(rx) = waiter_rx {
                        match tokio::time::timeout(Duration::from_millis(200), rx).await {
                            Ok(Ok((sid, waiting))) => return Ok((target_id, sid, waiting)),
                            _ => {
                                claim_state.lock().waiters.remove(&target_id);
                            }
                        }
                    }
                }

                // 若未开启浏览器级 auto-attach 或超时未收到 attach 事件，回退显式 attachToTarget。
                let attached = cdp
                    .call(
                        "Target.attachToTarget",
                        json!({"targetId": target_id, "flatten": true}),
                    )
                    .await?;
                let sid = attached
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| BrowserError::Cdp {
                        code: -32000,
                        message: "Target.attachToTarget missing sessionId".into(),
                    })?
                    .to_owned();
                Ok((target_id, sid, false))
            })
        })
    }
}

impl Drop for TargetRouter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn collect_persistent_guards(
    sessions_lock: &parking_lot::Mutex<Vec<Weak<BrowserSession>>>,
) -> Vec<Arc<RwLock<UrlGuard>>> {
    let mut guard = sessions_lock.lock();
    guard.retain(|w| w.strong_count() > 0);
    guard
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|s| s.browser_context_id().is_none())
        .map(|s| s.url_guard_handle())
        .collect()
}

async fn check_url_with_guards(guards: &[Arc<RwLock<UrlGuard>>], url: &str) -> bool {
    if guards.is_empty() {
        return UrlGuard::new(&[]).check_async(url).await.is_ok();
    }
    for handle in guards {
        let snapshot = handle.read().clone();
        if snapshot.check_async(url).await.is_err() {
            return false;
        }
    }
    true
}

fn is_browser_internal_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("chrome://")
        || lower.starts_with("chrome-extension://")
        || lower.starts_with("devtools://")
        || lower.starts_with("edge://")
        || lower.starts_with("brave://")
        || lower.starts_with("chrome-untrusted://")
}

/// 为无法唯一归属的多会话共享子 target 或外部 CDP 新建无主 target 安装路由器级 `Fetch.enable` 联合守卫；
/// 守卫安装失败时绝不放行（若为 page 则关闭）。
async fn adopt_shared_guarded_target(
    cdp: &CdpClient,
    shared_guarded: &parking_lot::Mutex<HashSet<String>>,
    cdp_session_id: &str,
    target_id: &str,
    target_type: &str,
    waiting_for_debugger: bool,
) {
    shared_guarded.lock().insert(cdp_session_id.to_owned());
    let fetch_res = cdp
        .call_session(
            cdp_session_id,
            "Fetch.enable",
            json!({"patterns": [{"urlPattern": "*", "requestStage": "Request"}]}),
        )
        .await;
    if let Err(err) = fetch_res {
        tracing::warn!(%err, target_type, "共享 target 启用 Fetch.enable 失败，拒绝放行");
        shared_guarded.lock().remove(cdp_session_id);
        if target_type == "page" && !target_id.is_empty() {
            let _ = cdp
                .call("Target.closeTarget", json!({"targetId": target_id}))
                .await;
        }
        return;
    }
    let _ = cdp
        .call_session(
            cdp_session_id,
            "Network.enable",
            json!({
                "maxTotalBufferSize": 1024 * 1024,
                "maxResourceBufferSize": 128 * 1024,
            }),
        )
        .await;
    if matches!(target_type, "page" | "iframe") {
        let _ = cdp
            .call_session(
                cdp_session_id,
                "Target.setAutoAttach",
                json!({
                    "autoAttach": true,
                    "waitForDebuggerOnStart": true,
                    "flatten": true,
                }),
            )
            .await;
    }
    if waiting_for_debugger {
        let _ = cdp
            .call_session_timeout(
                cdp_session_id,
                "Runtime.runIfWaitingForDebugger",
                json!({}),
                Duration::from_secs(2),
            )
            .await;
    }
}

async fn route_attached_target(
    cdp: CdpClient,
    sessions_lock: &parking_lot::Mutex<Vec<Weak<BrowserSession>>>,
    shared_guarded: &parking_lot::Mutex<HashSet<String>>,
    is_external_cdp: bool,
    item: EarlyAttach,
) {
    let EarlyAttach {
        cdp_session_id,
        target_id,
        target_type,
        opener_id,
        opener_frame_id,
        ctx_id,
        url,
        title,
        waiting: waiting_for_debugger,
    } = item;

    let active_sessions: Vec<Arc<BrowserSession>> = {
        let mut guard = sessions_lock.lock();
        guard.retain(|w| w.strong_count() > 0);
        guard.iter().filter_map(Weak::upgrade).collect()
    };

    // 若已被某个会话托管（例如重复 attach），放行后分离重复 sessionId。
    if !target_id.is_empty() && active_sessions.iter().any(|s| s.owns_target(&target_id)) {
        resume_and_detach(&cdp, &cdp_session_id, waiting_for_debugger).await;
        return;
    }
    if active_sessions
        .iter()
        .any(|s| s.owns_cdp_session(&cdp_session_id))
    {
        return;
    }

    // 1. 精确归属顺序：openerId -> openerFrameId -> 独立 browserContextId。
    let owner = opener_id
        .as_deref()
        .and_then(|op| active_sessions.iter().find(|s| s.owns_target(op)).cloned())
        .or_else(|| {
            opener_frame_id
                .as_deref()
                .and_then(|fid| active_sessions.iter().find(|s| s.owns_frame(fid)).cloned())
        })
        .or_else(|| {
            ctx_id.as_deref().and_then(|cid| {
                active_sessions
                    .iter()
                    .find(|s| s.browser_context_id() == Some(cid))
                    .cloned()
            })
        });

    if let Some(session) = owner {
        if target_type == "page" && !target_id.is_empty() {
            session
                .adopt_popup_tab(target_id, cdp_session_id, url, title, waiting_for_debugger)
                .await;
        } else {
            session
                .adopt_sub_target(
                    cdp_session_id,
                    target_id,
                    &target_type,
                    url,
                    None,
                    waiting_for_debugger,
                )
                .await;
        }
        return;
    }

    let persistent_sessions: Vec<Arc<BrowserSession>> = active_sessions
        .into_iter()
        .filter(|s| s.browser_context_id().is_none())
        .collect();

    // 2. 托管浏览器默认 context 下的无主 target（persistent 模式下的 `rel="noopener"` 弹窗与共享 worker）。
    if !is_external_cdp {
        if target_type == "page" && !target_id.is_empty() {
            // 仅处理运行期新建并暂停的无主页面（如 `rel="noopener"` 弹窗）；启动占位页
            //（waiting_for_debugger == false）与浏览器内置页必须直接分离，避免首会话误收编幽灵标签
            // 或在关闭会话时连带关闭占位页导致托管浏览器提前退出。
            if !waiting_for_debugger || is_browser_internal_url(&url) {
                resume_and_detach(&cdp, &cdp_session_id, waiting_for_debugger).await;
                return;
            }
            if persistent_sessions.len() == 1 {
                persistent_sessions[0]
                    .adopt_popup_tab(target_id, cdp_session_id, url, title, waiting_for_debugger)
                    .await;
                return;
            }
            if persistent_sessions.len() > 1 {
                // 多会话共享同一 persistent 实例且出现无 openerId 弹窗：无法确认归属哪一个项目，
                // 直接关闭以消除跨项目黑名单旁路。
                let _ = cdp
                    .call("Target.closeTarget", json!({"targetId": target_id}))
                    .await;
                return;
            }
        } else if persistent_sessions.len() == 1 {
            persistent_sessions[0]
                .adopt_sub_target(
                    cdp_session_id,
                    target_id,
                    &target_type,
                    url,
                    None,
                    waiting_for_debugger,
                )
                .await;
            return;
        } else if persistent_sessions.len() > 1 {
            // 多会话共享 persistent 实例下的非 page 子 target（service_worker / shared_worker / iframe）：
            // 由路由器级联合守卫安装 Fetch.enable，任一活跃会话的 deny_domains 均对其生效。
            adopt_shared_guarded_target(
                &cdp,
                shared_guarded,
                &cdp_session_id,
                &target_id,
                &target_type,
                waiting_for_debugger,
            )
            .await;
            return;
        }
    } else if !persistent_sessions.is_empty()
        && waiting_for_debugger
        && !is_browser_internal_url(&url)
    {
        // 3. 外部 cdp_url 下运行期新建且被暂停的无主 target（如受管页打开的 `noopener` 弹窗或 worker）：
        //    不触碰连接时已有（waiting_for_debugger == false）的用户标签页或 chrome:// 内置页，
        //    但对新建网页与子 target 安装联合 Fetch.enable 守卫，堵住 noopener 逃逸。
        if target_type == "page" && !target_id.is_empty() && !url.is_empty() {
            let guards: Vec<_> = persistent_sessions
                .iter()
                .map(|s| s.url_guard_handle())
                .collect();
            if !check_url_with_guards(&guards, &url).await {
                let _ = cdp
                    .call("Target.closeTarget", json!({"targetId": target_id}))
                    .await;
                return;
            }
        }
        adopt_shared_guarded_target(
            &cdp,
            shared_guarded,
            &cdp_session_id,
            &target_id,
            &target_type,
            waiting_for_debugger,
        )
        .await;
        return;
    }

    // 4. 不属于任何受管会话的 target（外部 cdp_url 既有用户页、浏览器内置页或启动占位页）：立即放行并分离。
    resume_and_detach(&cdp, &cdp_session_id, waiting_for_debugger).await;
}

async fn resume_and_detach(cdp: &CdpClient, cdp_session_id: &str, waiting_for_debugger: bool) {
    if waiting_for_debugger {
        let _ = cdp
            .call_session_timeout(
                cdp_session_id,
                "Runtime.runIfWaitingForDebugger",
                json!({}),
                Duration::from_secs(2),
            )
            .await;
    }
    let _ = cdp
        .call(
            "Target.detachFromTarget",
            json!({"sessionId": cdp_session_id}),
        )
        .await;
}

/// 单个托管（或外部附加）浏览器的运行句柄。
struct ManagedBrowser {
    cdp: CdpClient,
    child: Option<tokio::process::Child>,
    _stderr_drain: tokio::task::JoinSet<()>,
    /// 是否正在驱动 WSL2 下的 Windows 宿主机浏览器（用于上传文件路径转换）。
    is_windows_host: bool,
    /// 启动时关联的宿主持久化 Profile 目录（供冲突检测与 `reset_profile` 精准匹配受影响实例）。
    persistent_profile_dir: Option<PathBuf>,
    /// 空闲回收超时（秒）。
    idle_timeout_secs: u64,
    /// 该实例上所有会话关闭后的空闲起始时间。
    idle_since: Option<Instant>,
    /// 浏览器级 Target 自动附加路由器（生命周期随 `ManagedBrowser` 一起终止）。
    router: Arc<TargetRouter>,
    /// 持久化 Profile 跨进程共享文件锁（进程彻底停止后才释放）。
    _profile_lock: Option<ProfileFileLock>,
    /// `ephemeral` 模式的独立临时 `--user-data-dir`（停止后自动删除，绝不碰持久化 Profile）。
    _ephemeral_dir: Option<tempfile::TempDir>,
    #[cfg(windows)]
    _job: Option<WindowsJobObject>,
}

impl ManagedBrowser {
    async fn stop(mut self) {
        self.router.shutdown();
        // 托管子进程走 Browser.close + 等待/强杀；外部 cdp_url 绝不关用户浏览器，
        // 但必须撤销浏览器级 Target.setAutoAttach 防止残留暂停钩子冻住用户新标签页，再断开客户端。
        if self.child.is_some() {
            self.cdp.close().await;
            if let Some(mut child) = self.child.take() {
                let waited = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
                if waited.is_err() {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
            }
        } else {
            let _ = self
                .cdp
                .call_timeout(
                    "Target.setAutoAttach",
                    json!({
                        "autoAttach": false,
                        "waitForDebuggerOnStart": false,
                        "flatten": true,
                    }),
                    Duration::from_secs(1),
                )
                .await;
            self.cdp.disconnect();
        }
        // 显式确保子进程退出后再释放文件锁与临时目录。
        drop(self._profile_lock.take());
        drop(self._ephemeral_dir.take());
    }
}

struct SessionEntry {
    session: Arc<BrowserSession>,
    launch_key: LaunchKey,
}

struct RuntimeState {
    browsers: HashMap<LaunchKey, ManagedBrowser>,
    sessions: HashMap<String, SessionEntry>,
}

/// 进程级共享 `BrowserManager`（内部按有效配置键隔离不同启动配置的 Chromium 实例）。
pub struct BrowserManager {
    default_config: RwLock<BrowserConfig>,
    /// 串行化实例启动、Profile 重置、关闭与空闲回收，消除同进程并发竞争窗口。
    /// 锁序约定：永远先取 `lifecycle_lock` 再取 `state`，禁止反向加锁。
    lifecycle_lock: Mutex<()>,
    state: Mutex<RuntimeState>,
    events: broadcast::Sender<ManagerEvent>,
    watchdog: parking_lot::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl BrowserManager {
    pub fn new(config: BrowserConfig) -> Arc<Self> {
        let (events, _) = broadcast::channel(256);
        let manager = Arc::new(Self {
            default_config: RwLock::new(config),
            lifecycle_lock: Mutex::new(()),
            state: Mutex::new(RuntimeState {
                browsers: HashMap::new(),
                sessions: HashMap::new(),
            }),
            events,
            watchdog: parking_lot::Mutex::new(None),
        });
        manager.ensure_watchdog();
        manager
    }

    /// 订阅所有会话的浏览器状态变化与 AI 动作提示。
    pub fn subscribe_events(&self) -> broadcast::Receiver<ManagerEvent> {
        self.events.subscribe()
    }

    pub fn config(&self) -> BrowserConfig {
        self.default_config.read().clone()
    }

    /// 返回当前全部活跃会话的 ID（用于配置保存后按项目 cwd 逐一热更新）。
    pub async fn active_session_ids(&self) -> Vec<String> {
        self.state
            .lock()
            .await
            .sessions
            .iter()
            .filter(|(_, entry)| entry.session.state_snapshot().active)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// 查询指定活跃会话启动时生效的 `headless` 标志（无活跃会话时返回 `None`）。
    pub async fn session_headless(&self, session_id: &str) -> Option<bool> {
        self.state
            .lock()
            .await
            .sessions
            .get(session_id)
            .filter(|entry| entry.session.state_snapshot().active)
            .map(|entry| entry.session.is_headless())
    }

    /// 运行时状态摘要（供 `browser/probe` 附带活跃会话数与托管运行态）。
    pub async fn status_counts(&self) -> (bool, usize) {
        let state = self.state.lock().await;
        let running = state.browsers.values().any(|b| b.cdp.is_alive());
        let active_sessions = state
            .sessions
            .values()
            .filter(|entry| entry.session.state_snapshot().active)
            .count();
        (running, active_sessions)
    }

    /// 同步写入全局默认配置（不等待空闲浏览器回收，适合配置保存热路径）。
    pub fn set_default_config(&self, next: BrowserConfig) {
        *self.default_config.write() = next;
    }

    /// 回收全部已死亡或无活跃会话的空闲浏览器实例，确保后续会话按最新配置启动。
    pub async fn prune_idle_browsers(&self) {
        let _lifecycle = self.lifecycle_lock.lock().await;
        let to_stop = {
            let mut state = self.state.lock().await;
            let mut removed = prune_dead_entries(&mut state);
            let active_keys: HashSet<LaunchKey> = state
                .sessions
                .values()
                .map(|entry| entry.launch_key.clone())
                .collect();
            let idle_keys: Vec<LaunchKey> = state
                .browsers
                .keys()
                .filter(|key| !active_keys.contains(*key))
                .cloned()
                .collect();
            for key in idle_keys {
                if let Some(browser) = state.browsers.remove(&key) {
                    removed.push(browser);
                }
            }
            removed
        };
        for browser in to_stop {
            browser.stop().await;
        }
    }

    /// 热更新全局默认配置：回收全部已死亡或无活跃会话的空闲浏览器实例，确保后续会话按最新配置启动。
    pub async fn update_config(&self, next: BrowserConfig) {
        self.set_default_config(next);
        self.prune_idle_browsers().await;
    }

    /// 热更新单个活跃会话的项目级动态策略（`deny_domains` / `idle_timeout_secs` 立即生效）。
    pub async fn update_session_config(&self, session_id: &str, cfg: BrowserConfig) {
        let mut state = self.state.lock().await;
        let launch_key = if let Some(entry) = state.sessions.get(session_id) {
            entry.session.update_url_guard(&cfg.deny_domains);
            Some(entry.launch_key.clone())
        } else {
            None
        };
        if let Some(key) = launch_key
            && let Some(browser) = state.browsers.get_mut(&key)
        {
            browser.idle_timeout_secs = cfg.idle_timeout_secs.max(10);
        }
    }

    /// 获取已存在的会话句柄（不触发懒启动）。
    pub async fn get_session(&self, session_id: &str) -> Option<Arc<BrowserSession>> {
        self.state
            .lock()
            .await
            .sessions
            .get(session_id)
            .map(|entry| Arc::clone(&entry.session))
    }

    /// 返回指定会话的状态快照（不存在时使用全局默认配置填充非活跃态视口）。
    pub async fn session_state(&self, session_id: &str) -> BrowserStateSnapshot {
        let defaults = self.default_config.read().clone();
        self.session_state_with_defaults(session_id, &defaults)
            .await
    }

    /// 返回指定会话的状态快照（不存在时按调用方传入的项目级有效配置填充非活跃态视口）。
    pub async fn session_state_with_defaults(
        &self,
        session_id: &str,
        defaults: &BrowserConfig,
    ) -> BrowserStateSnapshot {
        match self.get_session(session_id).await {
            Some(session) => session.state_snapshot(),
            None => BrowserStateSnapshot {
                active: false,
                viewport_width: defaults.viewport_width,
                viewport_height: defaults.viewport_height,
                ..Default::default()
            },
        }
    }

    /// 按会话当前生效的项目级 `BrowserConfig` 获取或懒创建 `BrowserSession`。
    #[inline(never)]
    pub fn ensure_session<'a>(
        self: &'a Arc<Self>,
        session_id: &'a str,
        cfg: BrowserConfig,
    ) -> futures_util::future::BoxFuture<'a, Result<Arc<BrowserSession>, BrowserError>> {
        Box::pin(self.ensure_session_inner(session_id, cfg))
    }

    async fn ensure_session_inner(
        self: &Arc<Self>,
        session_id: &str,
        cfg: BrowserConfig,
    ) -> Result<Arc<BrowserSession>, BrowserError> {
        self.ensure_watchdog();
        if !cfg.enabled {
            return Err(BrowserError::Disabled);
        }
        let launch_key = LaunchKey::from_config(&cfg);

        // 持生命周期互斥锁，杜绝与 `reset_profile` 或并发启动产生竞争窗口。
        let _lifecycle = self.lifecycle_lock.lock().await;

        // 1. 若会话已存在且配置未变直接复用；若已失效或项目启动配置变化，则先同步清理旧会话。
        let old_session = {
            let mut state = self.state.lock().await;
            if let Some(entry) = state.sessions.get(session_id) {
                if entry.session.state_snapshot().active && entry.launch_key == launch_key {
                    entry.session.update_url_guard(&cfg.deny_domains);
                    let session = Arc::clone(&entry.session);
                    if let Some(browser) = state.browsers.get_mut(&launch_key) {
                        browser.idle_since = None;
                        browser.idle_timeout_secs = cfg.idle_timeout_secs.max(10);
                    }
                    return Ok(session);
                }
                let removed = state.sessions.remove(session_id);
                if let Some(ref old) = removed {
                    let old_key = &old.launch_key;
                    let still_used = state.sessions.values().any(|e| &e.launch_key == old_key);
                    if !still_used && let Some(b) = state.browsers.get_mut(old_key) {
                        b.idle_since = Some(Instant::now());
                    }
                }
                removed.map(|old| old.session)
            } else {
                None
            }
        };
        if let Some(old) = old_session {
            old.close_all().await;
        }

        // 2. 先清理所有已断连的死亡实例与非活跃会话；再检查是否可复用同键浏览器，
        //    或回收同持久化 Profile 目录上的空闲冲突实例以释放 Chromium SingletonLock。
        let target_persistent_dir = launch_key
            .uses_persistent_profile()
            .then(|| canonicalize_dir(&resolve_profile_dir_on_host(&cfg)));
        let mut browsers_to_stop: Vec<ManagedBrowser> = Vec::new();
        let mut busy_err: Option<BrowserError> = None;
        let existing_or_reusable = {
            let mut state = self.state.lock().await;
            browsers_to_stop.extend(prune_dead_entries(&mut state));

            if let Some(b) = state.browsers.get(&launch_key) {
                Some((b.cdp.clone(), b.is_windows_host, Arc::clone(&b.router)))
            } else {
                if let Some(ref want_dir) = target_persistent_dir {
                    let conflicting_keys: Vec<LaunchKey> = state
                        .browsers
                        .iter()
                        .filter(|(key, browser)| {
                            **key != launch_key
                                && key.uses_persistent_profile()
                                && browser
                                    .persistent_profile_dir
                                    .as_ref()
                                    .is_some_and(|dir| canonicalize_dir(dir) == *want_dir)
                        })
                        .map(|(key, _)| key.clone())
                        .collect();
                    for key in &conflicting_keys {
                        let active_on_conflict = state
                            .sessions
                            .values()
                            .filter(|e| &e.launch_key == key && e.session.state_snapshot().active)
                            .count();
                        if active_on_conflict > 0 {
                            busy_err = Some(BrowserError::Busy(format!(
                                "persistent browser profile `{}` is currently held by {active_on_conflict} active session(s) with a different launch configuration (e.g. headless vs headed); close them or switch this project to `profile_mode = \"ephemeral\"`",
                                want_dir.display()
                            )));
                            break;
                        }
                    }
                    if busy_err.is_none() {
                        for key in conflicting_keys {
                            if let Some(idle) = state.browsers.remove(&key) {
                                browsers_to_stop.push(idle);
                            }
                        }
                    }
                }
                None
            }
        };

        for browser in browsers_to_stop {
            browser.stop().await;
        }
        if let Some(err) = busy_err {
            return Err(err);
        }

        let (cdp, is_windows_host, router) = if let Some(reusable) = existing_or_reusable {
            reusable
        } else {
            let launched = launch_or_attach(&cfg, &launch_key).await?;
            let triple = (
                launched.cdp.clone(),
                launched.is_windows_host,
                Arc::clone(&launched.router),
            );
            let mut state = self.state.lock().await;
            state.browsers.insert(launch_key.clone(), launched);
            triple
        };

        let browser_context_id = if cfg.profile_mode == ProfileMode::Ephemeral {
            let res = cdp
                .call(
                    "Target.createBrowserContext",
                    json!({"disposeOnDetach": true}),
                )
                .await?;
            res.get("browserContextId")
                .and_then(Value::as_str)
                .map(str::to_owned)
        } else {
            None
        };

        let url_guard = Arc::new(RwLock::new(UrlGuard::new(&cfg.deny_domains)));
        let creator = router.tab_creator();
        // 先注册会话到 TargetRouter，再打开首个页签，彻底消除首 tab 创建与路由器感知之间的窗口。
        let session = BrowserSession::new_unopened(
            session_id.to_owned(),
            cdp,
            browser_context_id,
            url_guard,
            is_windows_host,
            cfg.headless,
            cfg.viewport_width,
            cfg.viewport_height,
            self.events.clone(),
            Some(creator),
        );
        router.register_session(&session);
        if let Err(err) = session.open_new_tab().await {
            session.close_all().await;
            return Err(err);
        }

        let mut state = self.state.lock().await;
        if let Some(browser) = state.browsers.get_mut(&launch_key) {
            browser.idle_since = None;
            browser.idle_timeout_secs = cfg.idle_timeout_secs.max(10);
        }
        state.sessions.insert(
            session_id.to_owned(),
            SessionEntry {
                session: Arc::clone(&session),
                launch_key,
            },
        );
        Ok(session)
    }

    /// 订阅已有会话的 Screencast（若会话尚未激活则返回 `None`）。
    #[inline(never)]
    pub fn subscribe_screencast<'a>(
        &'a self,
        session_id: &'a str,
        max_width: Option<u32>,
        max_height: Option<u32>,
    ) -> futures_util::future::BoxFuture<'a, Option<ScreencastSubscription>> {
        Box::pin(async move {
            let session = self.get_session(session_id).await?;
            Some(session.subscribe_screencast(max_width, max_height).await)
        })
    }

    /// 显式关闭指定会话的浏览器标签页/无痕上下文。
    #[inline(never)]
    pub fn close_session<'a>(
        &'a self,
        session_id: &'a str,
    ) -> futures_util::future::BoxFuture<'a, BrowserStateSnapshot> {
        Box::pin(self.close_session_inner(session_id))
    }

    async fn close_session_inner(&self, session_id: &str) -> BrowserStateSnapshot {
        let removed = {
            let mut state = self.state.lock().await;
            let removed = state.sessions.remove(session_id);
            if let Some(ref entry) = removed {
                let key = &entry.launch_key;
                let still_used = state.sessions.values().any(|e| &e.launch_key == key);
                if !still_used && let Some(browser) = state.browsers.get_mut(key) {
                    browser.idle_since = Some(Instant::now());
                }
            }
            removed
        };
        if let Some(entry) = removed {
            entry.session.close_all().await;
        }
        self.session_state(session_id).await
    }

    /// 安全清理持久化 Profile 目录：
    /// - 全程持有进程内 `lifecycle_lock`，阻止并发 `ensure_session` 在删除期间启动新浏览器；
    /// - `force == false` 且存在占用该持久化 Profile 的活跃会话时返回 `BrowserError::Busy`；
    /// - 获取跨进程排他文件锁（`ProfileFileLock::try_exclusive`），防止删除其他 `moc` 进程的活动 Profile。
    #[inline(never)]
    pub fn reset_profile(
        &self,
        force: bool,
    ) -> futures_util::future::BoxFuture<'_, Result<PathBuf, BrowserError>> {
        Box::pin(self.reset_profile_inner(force))
    }

    async fn reset_profile_inner(&self, force: bool) -> Result<PathBuf, BrowserError> {
        let _lifecycle = self.lifecycle_lock.lock().await;

        let cfg = self.default_config.read().clone();
        let target_dir = resolve_profile_dir_on_host(&cfg);
        let canonical_target = canonicalize_dir(&target_dir);

        let mut busy_err: Option<BrowserError> = None;
        let (to_close, to_stop) = {
            let mut state = self.state.lock().await;
            // 先回收已断连的死实例与死会话，避免残留文件锁或已死会话导致 Busy 误报。
            let mut browsers = prune_dead_entries(&mut state);
            let affected_keys: HashSet<LaunchKey> = state
                .browsers
                .iter()
                .filter(|(key, browser)| {
                    key.uses_persistent_profile()
                        && browser
                            .persistent_profile_dir
                            .as_ref()
                            .is_some_and(|dir| canonicalize_dir(dir) == canonical_target)
                })
                .map(|(key, _)| key.clone())
                .collect();

            let active_count = state
                .sessions
                .values()
                .filter(|entry| {
                    affected_keys.contains(&entry.launch_key)
                        && entry.session.state_snapshot().active
                })
                .count();

            if active_count > 0 && !force {
                busy_err = Some(BrowserError::Busy(format!(
                    "{active_count} active browser session(s) are running; close them or force reset"
                )));
                (Vec::new(), browsers)
            } else {
                let session_ids: Vec<String> = state
                    .sessions
                    .iter()
                    .filter(|(_, entry)| affected_keys.contains(&entry.launch_key))
                    .map(|(id, _)| id.clone())
                    .collect();
                let mut sessions = Vec::with_capacity(session_ids.len());
                for id in session_ids {
                    if let Some(entry) = state.sessions.remove(&id) {
                        sessions.push(entry.session);
                    }
                }
                for key in affected_keys {
                    if let Some(browser) = state.browsers.remove(&key) {
                        browsers.push(browser);
                    }
                }
                (sessions, browsers)
            }
        };

        for session in to_close {
            session.close_all().await;
        }
        // 必须先彻底停止已死/受影响的托管浏览器并释放本进程共享锁，再返回 Busy 或申请排他锁。
        for browser in to_stop {
            browser.stop().await;
        }
        if let Some(err) = busy_err {
            return Err(err);
        }

        // 跨进程所有权校验：若其他 `moc` 进程正持有该持久化 Profile 的共享锁或排他锁，立即拒绝删除。
        let _exclusive_lock = ProfileFileLock::try_exclusive(&target_dir)?;

        if target_dir.exists() {
            tokio::fs::remove_dir_all(&target_dir).await?;
        }
        Ok(target_dir)
    }

    /// 进程退出时强制回收全部会话与托管浏览器子进程。
    #[inline(never)]
    pub fn shutdown(&self) -> futures_util::future::BoxFuture<'_, ()> {
        Box::pin(self.shutdown_inner())
    }

    async fn shutdown_inner(&self) {
        if let Some(task) = self.watchdog.lock().take() {
            task.abort();
        }
        let _lifecycle = self.lifecycle_lock.lock().await;
        let (sessions, browsers) = {
            let mut state = self.state.lock().await;
            let sessions: Vec<Arc<BrowserSession>> = state
                .sessions
                .drain()
                .map(|(_, entry)| entry.session)
                .collect();
            let browsers: Vec<ManagedBrowser> =
                state.browsers.drain().map(|(_, browser)| browser).collect();
            (sessions, browsers)
        };
        for session in sessions {
            session.close_all().await;
        }
        for browser in browsers {
            browser.stop().await;
        }
    }

    fn ensure_watchdog(self: &Arc<Self>) {
        let mut slot = self.watchdog.lock();
        if slot.is_some() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let weak = Arc::downgrade(self);
        let task = handle.spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                let Some(manager) = weak.upgrade() else {
                    break;
                };
                // 拿不到 lifecycle_lock（如正在启动或重置）时跳过本轮巡检。
                let Ok(_lifecycle) = manager.lifecycle_lock.try_lock() else {
                    continue;
                };
                let expired = {
                    let mut state = manager.state.lock().await;
                    let mut out = prune_dead_entries(&mut state);
                    let RuntimeState { browsers, sessions } = &mut *state;
                    let mut expired_keys = Vec::new();
                    for (key, browser) in browsers.iter_mut() {
                        let has_sessions = sessions
                            .values()
                            .any(|e| &e.launch_key == key && e.session.state_snapshot().active);
                        let has_screencast = sessions.values().any(|e| {
                            &e.launch_key == key
                                && e.session.state_snapshot().active
                                && e.session.screencast_subscriber_count() > 0
                        });
                        if !has_sessions && !has_screencast {
                            let timeout = Duration::from_secs(browser.idle_timeout_secs.max(10));
                            let since = *browser.idle_since.get_or_insert_with(Instant::now);
                            if since.elapsed() >= timeout {
                                expired_keys.push(key.clone());
                            }
                        } else {
                            browser.idle_since = None;
                        }
                    }
                    for key in expired_keys {
                        if let Some(browser) = browsers.remove(&key) {
                            out.push(browser);
                        }
                    }
                    out
                };
                for browser in expired {
                    tracing::info!("回收已退出或达到空闲超时的托管浏览器");
                    browser.stop().await;
                }
            }
        });
        *slot = Some(task);
    }
}

/// 清理已断连（`!cdp.is_alive()`）的浏览器实例与非活跃（`!session.state_snapshot().active`）会话条目；
/// 返回待在锁外 `stop().await` 的已死浏览器（以释放跨进程文件锁、子进程句柄与临时目录）。
fn prune_dead_entries(state: &mut RuntimeState) -> Vec<ManagedBrowser> {
    let dead_keys: Vec<LaunchKey> = state
        .browsers
        .iter()
        .filter(|(_, browser)| !browser.cdp.is_alive())
        .map(|(key, _)| key.clone())
        .collect();
    let mut dead_browsers = Vec::with_capacity(dead_keys.len());
    for key in &dead_keys {
        if let Some(browser) = state.browsers.remove(key) {
            dead_browsers.push(browser);
        }
    }
    state.sessions.retain(|_, entry| {
        state.browsers.contains_key(&entry.launch_key) && entry.session.state_snapshot().active
    });
    let RuntimeState { browsers, sessions } = state;
    for (key, browser) in browsers.iter_mut() {
        let has_sessions = sessions.values().any(|e| &e.launch_key == key);
        if !has_sessions {
            browser.idle_since.get_or_insert_with(Instant::now);
        }
    }
    dead_browsers
}

fn canonicalize_dir(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// 解析本机文件系统上对应的持久化 Profile 目录（WSL2 Mirrored 驱动 Windows 浏览器时指向 Windows NTFS）。
fn resolve_profile_dir_on_host(cfg: &BrowserConfig) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        use crate::discovery::{WslMode, detect_wsl_mode};
        if detect_wsl_mode() == WslMode::Mirrored
            && let Ok(cand) = resolve_executable(&cfg.executable)
            && cand.origin == BrowserOrigin::WindowsHost
            && let Some((linux_ntfs, _)) = wsl_windows_profile_dir("default")
        {
            return linux_ntfs;
        }
    }
    cfg.profile_dir.clone()
}

/// 在已连接的 `CdpClient` 上先订阅可靠事件队列，再开启目标发现与浏览器级暂停自动附加（覆盖所有 popup 与子 target）。
async fn setup_cdp_router(cdp: &CdpClient, is_external_cdp: bool) -> Arc<TargetRouter> {
    let router = TargetRouter::start(cdp.clone(), is_external_cdp);
    let _ = cdp
        .call("Target.setDiscoverTargets", json!({"discover": true}))
        .await;
    let auto_attach_ok = cdp
        .call(
            "Target.setAutoAttach",
            json!({
                "autoAttach": true,
                "waitForDebuggerOnStart": true,
                "flatten": true,
            }),
        )
        .await
        .is_ok();
    router.set_auto_attach_enabled(auto_attach_ok);
    router
}

/// 启动托管浏览器或附加外部 `cdp_url`。
async fn launch_or_attach(
    cfg: &BrowserConfig,
    launch_key: &LaunchKey,
) -> Result<ManagedBrowser, BrowserError> {
    // 1. 优先处理显式外部 cdp_url 附加
    let cdp_url = launch_key.cdp_url.as_str();
    if !cdp_url.is_empty() {
        let ws_url = resolve_cdp_ws_url(cdp_url).await?;
        let transport = CdpTransport::connect_websocket(&ws_url).await?;
        let cdp = CdpClient::new(transport);
        let router = setup_cdp_router(&cdp, true).await;
        return Ok(ManagedBrowser {
            cdp,
            child: None,
            _stderr_drain: Default::default(),
            is_windows_host: false,
            persistent_profile_dir: None,
            idle_timeout_secs: cfg.idle_timeout_secs.max(10),
            idle_since: None,
            router,
            _profile_lock: None,
            _ephemeral_dir: None,
            #[cfg(windows)]
            _job: None,
        });
    }

    // 2. 解析浏览器可执行文件
    let candidate = resolve_executable(&cfg.executable).map_err(BrowserError::NoBrowser)?;
    let is_windows_host = candidate.origin == BrowserOrigin::WindowsHost;

    // 3. 决定 Profile 目录与跨进程锁：
    //    - Ephemeral 模式：使用独立临时目录，绝不读写宿主持久化 Profile；
    //    - Persistent 模式：获取持久化 Profile 跨进程共享锁后再启动浏览器。
    let (
        host_profile_dir,
        browser_profile_arg,
        persistent_profile_dir,
        profile_lock,
        ephemeral_dir,
    ) = if cfg.profile_mode == ProfileMode::Ephemeral {
        let temp = if is_windows_host {
            let (linux_ntfs, _) = wsl_windows_profile_dir("ephemeral-runs").ok_or_else(|| {
                    BrowserError::Launch(
                        "cannot resolve Windows %LOCALAPPDATA% path under /mnt/c/Users for ephemeral profile"
                            .into(),
                    )
                })?;
            std::fs::create_dir_all(&linux_ntfs)?;
            tempfile::Builder::new()
                .prefix("moc-ephemeral-")
                .tempdir_in(&linux_ntfs)?
        } else {
            tempfile::Builder::new()
                .prefix("moc-browser-ephemeral-")
                .tempdir()?
        };
        let host_dir = temp.path().to_path_buf();
        let arg = if is_windows_host {
            wsl_to_windows_path(&host_dir).ok_or_else(|| {
                BrowserError::Launch(
                    "cannot map ephemeral profile path to Windows host path".into(),
                )
            })?
        } else {
            host_dir.to_string_lossy().into_owned()
        };
        (host_dir, arg, None, None, Some(temp))
    } else if is_windows_host {
        let (linux_ntfs, win_path) = wsl_windows_profile_dir("default").ok_or_else(|| {
            BrowserError::Launch(
                "cannot resolve Windows %LOCALAPPDATA% path under /mnt/c/Users for browser profile"
                    .into(),
            )
        })?;
        let lock = ProfileFileLock::try_shared(&linux_ntfs)?;
        std::fs::create_dir_all(&linux_ntfs)?;
        (
            linux_ntfs.clone(),
            win_path,
            Some(linux_ntfs),
            Some(lock),
            None,
        )
    } else {
        let dir = cfg.profile_dir.clone();
        let lock = ProfileFileLock::try_shared(&dir)?;
        std::fs::create_dir_all(&dir)?;
        let arg = dir.to_string_lossy().into_owned();
        (dir.clone(), arg, Some(dir), Some(lock), None)
    };

    let mut args = vec![
        format!("--user-data-dir={browser_profile_arg}"),
        format!(
            "--window-size={},{}",
            cfg.viewport_width, cfg.viewport_height
        ),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-background-networking".into(),
        "--disable-background-timer-throttling".into(),
        "--disable-backgrounding-occluded-windows".into(),
        "--disable-renderer-backgrounding".into(),
        "--disable-features=CalculateNativeWinOcclusion,Translate".into(),
        "--disable-blink-features=AutomationControlled".into(),
        "--disable-popup-blocking".into(),
        "--metrics-recording-only".into(),
    ];
    cfg.proxy.chromium_args(&mut args);
    if cfg.headless {
        args.push("--headless=new".into());
    }
    // Linux 无桌面环境（SSH / 容器 / 纯终端）显式禁用系统钥匙串，避免 org.freedesktop.secrets 25s 卡顿。
    #[cfg(target_os = "linux")]
    if !is_windows_host
        && std::env::var_os("XDG_CURRENT_DESKTOP")
            .map(|v| v.is_empty())
            .unwrap_or(true)
    {
        args.push("--password-store=basic".into());
    }

    // 4. Unix 本机优先使用 `--remote-debugging-pipe`（零 TCP 端口），Windows/WSL2→Windows 走 WS
    #[cfg(unix)]
    if !is_windows_host {
        args.push("--remote-debugging-pipe".into());
        args.push("about:blank".into());
        let (mut child, transport) = crate::transport::spawn_chromium_pipe_with_proxy(
            Path::new(&candidate.path),
            &args,
            &cfg.proxy,
        )?;
        let cdp = CdpClient::new(transport);
        // 握手验证浏览器已就绪，显式 30s 超时防止异常挂死
        match tokio::time::timeout(
            Duration::from_secs(30),
            cdp.call("Browser.getVersion", json!({})),
        )
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(BrowserError::Launch(format!(
                    "browser started but CDP pipe handshake failed: {err}"
                )));
            }
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(BrowserError::Launch(
                    "browser started but CDP pipe handshake timed out after 30s".into(),
                ));
            }
        }
        let router = setup_cdp_router(&cdp, false).await;
        return Ok(ManagedBrowser {
            cdp,
            child: Some(child),
            _stderr_drain: Default::default(),
            is_windows_host: false,
            persistent_profile_dir,
            idle_timeout_secs: cfg.idle_timeout_secs.max(10),
            idle_since: None,
            router,
            _profile_lock: profile_lock,
            _ephemeral_dir: ephemeral_dir,
        });
    }

    // 5. WebSocket 模式（Windows 本机 / WSL2→Windows）：--remote-debugging-port=0 + DevToolsActivePort
    let active_port_file = host_profile_dir.join("DevToolsActivePort");
    let _ = std::fs::remove_file(&active_port_file);

    args.push("--remote-debugging-port=0".into());
    args.push("about:blank".into());

    let mut command = tokio::process::Command::new(&candidate.path);
    cfg.proxy.apply(command.as_std_mut());
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|err| BrowserError::Launch(format!("failed to spawn browser: {}", err.kind())))?;

    #[cfg(windows)]
    let job = child.id().and_then(WindowsJobObject::attach_pid);

    let (ws_url, stderr_drain) = match startup::wait_for_port(
        &active_port_file,
        &mut child,
        Duration::from_secs(30),
    )
    .await
    {
        Ok(ready) => ready,
        Err(err) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(err);
        }
    };

    let transport = match CdpTransport::connect_websocket(&ws_url).await {
        Ok(t) => t,
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let hint = if is_windows_host {
                "; check mirrored networking for WSL2"
            } else {
                ""
            };
            return Err(BrowserError::Launch(format!(
                "failed to connect to the browser debugging endpoint{hint}"
            )));
        }
    };

    let cdp = CdpClient::new(transport);
    let router = setup_cdp_router(&cdp, false).await;
    Ok(ManagedBrowser {
        cdp,
        child: Some(child),
        _stderr_drain: stderr_drain,
        is_windows_host,
        persistent_profile_dir,
        idle_timeout_secs: cfg.idle_timeout_secs.max(10),
        idle_since: None,
        router,
        _profile_lock: profile_lock,
        _ephemeral_dir: ephemeral_dir,
        #[cfg(windows)]
        _job: job,
    })
}

async fn resolve_cdp_ws_url(raw: &str) -> Result<String, BrowserError> {
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("ws://") || lower.starts_with("wss://") {
        return Ok(raw.to_owned());
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let endpoint = format!("{}/json/version", raw.trim_end_matches('/'));
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .no_proxy()
            .build()
            .map_err(|err| BrowserError::Transport(err.to_string()))?;
        let json: Value = client
            .get(&endpoint)
            .send()
            .await
            .map_err(|err| BrowserError::Transport(format!("failed to query `{endpoint}`: {err}")))?
            .error_for_status()
            .map_err(|err| BrowserError::Transport(format!("`{endpoint}` returned error: {err}")))?
            .json()
            .await
            .map_err(|err| {
                BrowserError::Transport(format!("invalid JSON from `{endpoint}`: {err}"))
            })?;
        return json
            .get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                BrowserError::Transport(
                    "CDP /json/version response missing `webSocketDebuggerUrl`".into(),
                )
            });
    }
    Err(BrowserError::InvalidArgument(
        "cdp_url must start with http://, https://, ws://, or wss://".into(),
    ))
}

/// Windows 平台 Job Object：确保主进程退出或崩溃时自动终止托管浏览器子进程树。
#[cfg(windows)]
struct WindowsJobObject {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for WindowsJobObject {}
#[cfg(windows)]
unsafe impl Sync for WindowsJobObject {}

#[cfg(windows)]
impl WindowsJobObject {
    fn attach_pid(pid: u32) -> Option<Self> {
        use std::mem::{size_of, zeroed};
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
        };

        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                CloseHandle(job);
                return None;
            }
            let proc_handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
            if !proc_handle.is_null() {
                let _ = AssignProcessToJobObject(job, proc_handle);
                CloseHandle(proc_handle);
            }
            Some(Self { handle: job })
        }
    }
}

#[cfg(windows)]
impl Drop for WindowsJobObject {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reset_profile_respects_cross_process_lock_and_deletes_when_released() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("browser-profile");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("Cookies"), "data").unwrap();

        let cfg = BrowserConfig {
            profile_dir: profile.clone(),
            // 避免在 WSL2 Mirrored 环境下把测试目录改写成 Windows 真实 Profile 目录
            executable: "/nonexistent-test-browser".into(),
            ..Default::default()
        };
        let manager = BrowserManager::new(cfg);

        // 模拟另一个 moc 进程正占用同一持久化 Profile（持有共享锁）
        let other_proc_lock = ProfileFileLock::try_shared(&profile).unwrap();
        let err = manager.reset_profile(false).await.unwrap_err();
        assert!(matches!(err, BrowserError::Busy(_)));
        assert!(profile.exists(), "其他进程持有锁时不得删除 Profile 目录");

        // 即便 force=true，也不应强删其他活进程正在使用的 Profile
        let err_force = manager.reset_profile(true).await.unwrap_err();
        assert!(matches!(err_force, BrowserError::Busy(_)));
        assert!(profile.exists());

        // 释放外部进程锁后重置成功
        drop(other_proc_lock);
        let removed = manager.reset_profile(false).await.unwrap();
        assert_eq!(removed, profile);
        assert!(!profile.exists());
        manager.shutdown().await;
    }

    #[test]
    fn launch_key_separates_ephemeral_and_project_overrides() {
        let base = BrowserConfig {
            profile_dir: PathBuf::from("/tmp/p"),
            ..Default::default()
        };
        let ephemeral = BrowserConfig {
            profile_mode: ProfileMode::Ephemeral,
            ..base.clone()
        };
        let headed = BrowserConfig {
            headless: false,
            ..base.clone()
        };
        let custom_cdp = BrowserConfig {
            cdp_url: "http://127.0.0.1:9222".into(),
            ..base.clone()
        };

        let k_base = LaunchKey::from_config(&base);
        let k_eph = LaunchKey::from_config(&ephemeral);
        let k_headed = LaunchKey::from_config(&headed);
        let k_cdp = LaunchKey::from_config(&custom_cdp);

        assert_ne!(k_base, k_eph);
        assert_ne!(k_base, k_headed);
        assert_ne!(k_base, k_cdp);
        let direct = |mut config: BrowserConfig| {
            config.proxy = moc_network::Route::direct();
            LaunchKey::from_config(&config)
        };
        assert_ne!(k_base, direct(base));
        assert_eq!(k_cdp, direct(custom_cdp));
        assert!(k_base.uses_persistent_profile());
        assert!(!k_eph.uses_persistent_profile());
        assert!(!k_cdp.uses_persistent_profile());
    }

    #[tokio::test]
    async fn target_router_claims_early_attach_and_guards_shared_worker_and_external_stop() {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (client_io, server_io) = tokio::io::duplex(32 * 1024);
            let (cr, cw) = tokio::io::split(client_io);
            let (sr, sw) = tokio::io::split(server_io);
            let cdp = CdpClient::new(CdpTransport::from_nul_pipe(cr, cw));
            let mut server = CdpTransport::from_nul_pipe(sr, sw);
            let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
            let (observed_tx, mut observed) =
                tokio::sync::mpsc::unbounded_channel::<(Option<String>, String, Value)>();

            let server_tx = server.tx.clone();
            let pusher = tokio::spawn(async move {
                while let Some(ev) = events_rx.recv().await {
                    if server_tx.send(ev).await.is_err() {
                        break;
                    }
                }
            });

            let mock_events_tx = events_tx.clone();
            let mock = tokio::spawn(async move {
                let mut tab_seq = 0u32;
                while let Some(Ok(raw)) = server.rx.recv().await {
                    let req: Value = serde_json::from_str(&raw).unwrap();
                    let id = req["id"].clone();
                    let method = req["method"].as_str().unwrap().to_owned();
                    let sid = req
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let params = req.get("params").cloned().unwrap_or(json!({}));
                    observed_tx
                        .send((sid.clone(), method.clone(), params.clone()))
                        .unwrap();

                    // 模拟 Chromium 134+ 校验：非 newWindow 的 Target.createTarget 禁止携带窗口几何参数
                    if method == "Target.createTarget"
                        && params.get("newWindow").and_then(Value::as_bool) != Some(true)
                        && ["left", "top", "width", "height", "windowState"]
                            .iter()
                            .any(|key| params.get(*key).is_some())
                    {
                        server
                            .tx
                            .try_send(
                                json!({
                                    "id": id,
                                    "error": {
                                        "code": -32602,
                                        "message": "Target position can only be set for new windows"
                                    }
                                })
                                .to_string(),
                            )
                            .unwrap();
                        continue;
                    }

                    let result = match method.as_str() {
                        "Target.createTarget" => {
                            tab_seq += 1;
                            let tid = format!("page-{tab_seq}");
                            // 模拟 Chromium 在 Target.createTarget 响应之前先发出 auto-attach 事件
                            let _ = mock_events_tx.send(
                                json!({
                                    "method": "Target.attachedToTarget",
                                    "params": {
                                        "sessionId": format!("auto-{tid}"),
                                        "targetInfo": {
                                            "targetId": tid,
                                            "type": "page",
                                            "url": "about:blank",
                                        },
                                        "waitingForDebugger": true,
                                    }
                                })
                                .to_string(),
                            );
                            tokio::time::sleep(Duration::from_millis(15)).await;
                            json!({"targetId": format!("page-{tab_seq}")})
                        }
                        "Page.getFrameTree" => json!({"frameTree": {"frame": {"id": "frame-1"}}}),
                        _ => json!({}),
                    };
                    server
                        .tx
                        .try_send(json!({"id": id, "result": result}).to_string())
                        .unwrap();
                }
            });

            let router = setup_cdp_router(&cdp, false).await;
            let (mgr_ev, _) = broadcast::channel(16);

            // 创建两个共享同一 persistent 浏览器的会话，各自设置不同黑名单
            let s1 = BrowserSession::new_unopened(
                "s1".into(),
                cdp.clone(),
                None,
                Arc::new(RwLock::new(UrlGuard::new(&["secret-a.example".into()]))),
                false,
                true,
                1280,
                800,
                mgr_ev.clone(),
                Some(router.tab_creator()),
            );
            router.register_session(&s1);
            assert_eq!(s1.open_new_tab().await.unwrap(), "page-1");
            assert!(s1.owns_cdp_session("auto-page-1"));

            // 模拟浏览器启动既有 about:blank 占位页（waitingForDebugger=false）晚于首会话注册到达：
            // 必须直接分离，不得被首会话误收编为幽灵页签。
            while observed.try_recv().is_ok() {}
            events_tx
                .send(
                    json!({
                        "method": "Target.attachedToTarget",
                        "params": {
                            "sessionId": "startup-blank-sid",
                            "targetInfo": {
                                "targetId": "startup-blank",
                                "type": "page",
                                "url": "about:blank",
                            },
                            "waitingForDebugger": false,
                        }
                    })
                    .to_string(),
                )
                .unwrap();
            loop {
                let (_, method, params) = observed.recv().await.unwrap();
                if method == "Target.detachFromTarget"
                    && params.get("sessionId").and_then(Value::as_str) == Some("startup-blank-sid")
                {
                    break;
                }
            }
            assert!(!s1.owns_target("startup-blank"));
            assert_eq!(s1.state_snapshot().tab_count, 1);

            let s2 = BrowserSession::new_unopened(
                "s2".into(),
                cdp.clone(),
                None,
                Arc::new(RwLock::new(UrlGuard::new(&["secret-b.example".into()]))),
                false,
                true,
                1280,
                800,
                mgr_ev,
                Some(router.tab_creator()),
            );
            router.register_session(&s2);
            assert_eq!(s2.open_new_tab().await.unwrap(), "page-2");
            assert!(s2.owns_cdp_session("auto-page-2"));

            // 清空初始化阶段记录的 CDP 调用
            while observed.try_recv().is_ok() {}

            // 模拟多会话共享 persistent 浏览器中冒出一个无 openerId 的 service_worker：
            // 路由器必须先安装 Fetch.enable 再放行，并按 s1 + s2 联合黑名单拦截请求。
            events_tx
                .send(
                    json!({
                        "method": "Target.attachedToTarget",
                        "params": {
                            "sessionId": "sw-shared-1",
                            "targetInfo": {
                                "targetId": "worker-1",
                                "type": "service_worker",
                                "url": "https://app.example/sw.js",
                            },
                            "waitingForDebugger": true,
                        }
                    })
                    .to_string(),
                )
                .unwrap();

            let mut saw_fetch_enable = false;
            let mut saw_run_debugger = false;
            while !(saw_fetch_enable && saw_run_debugger) {
                let (sid, method, _) = observed.recv().await.unwrap();
                if sid.as_deref() == Some("sw-shared-1") {
                    if method == "Fetch.enable" {
                        saw_fetch_enable = true;
                    } else if method == "Runtime.runIfWaitingForDebugger" {
                        assert!(
                            saw_fetch_enable,
                            "共享 worker 必须先安装 Fetch.enable 再放行"
                        );
                        saw_run_debugger = true;
                    }
                }
            }

            // 发送命中 s2 黑名单的请求，必须被联合守卫阻断
            events_tx
                .send(
                    json!({
                        "method": "Fetch.requestPaused",
                        "sessionId": "sw-shared-1",
                        "params": {
                            "requestId": "sw-req-1",
                            "request": {"url": "https://secret-b.example/leak"},
                        }
                    })
                    .to_string(),
                )
                .unwrap();
            loop {
                let (sid, method, params) = observed.recv().await.unwrap();
                if sid.as_deref() == Some("sw-shared-1") && method == "Fetch.failRequest" {
                    assert_eq!(params["requestId"], "sw-req-1");
                    assert_eq!(params["errorReason"], "BlockedByClient");
                    break;
                }
            }

            // 模拟共享 iframe 内部通过 session-scoped Target.attachedToTarget 派生嵌套 dedicated worker：
            // 路由器必须拦截并先装 Fetch.enable 再放行，且同样受联合黑名单约束，并在 detached 时清理。
            events_tx
                .send(
                    json!({
                        "method": "Target.attachedToTarget",
                        "params": {
                            "sessionId": "iframe-shared-1",
                            "targetInfo": {
                                "targetId": "frame-target-1",
                                "type": "iframe",
                                "url": "https://app.example/embed",
                            },
                            "waitingForDebugger": true,
                        }
                    })
                    .to_string(),
                )
                .unwrap();
            loop {
                let (sid, method, _) = observed.recv().await.unwrap();
                if sid.as_deref() == Some("iframe-shared-1")
                    && method == "Runtime.runIfWaitingForDebugger"
                {
                    break;
                }
            }

            events_tx
                .send(
                    json!({
                        "method": "Target.attachedToTarget",
                        "sessionId": "iframe-shared-1",
                        "params": {
                            "sessionId": "nested-worker-1",
                            "targetInfo": {
                                "targetId": "nested-w1",
                                "type": "worker",
                                "url": "https://app.example/worker.js",
                            },
                            "waitingForDebugger": true,
                        }
                    })
                    .to_string(),
                )
                .unwrap();
            let mut saw_nested_fetch = false;
            let mut saw_nested_resume = false;
            while !(saw_nested_fetch && saw_nested_resume) {
                let (sid, method, _) = observed.recv().await.unwrap();
                if sid.as_deref() == Some("nested-worker-1") {
                    if method == "Fetch.enable" {
                        saw_nested_fetch = true;
                    } else if method == "Runtime.runIfWaitingForDebugger" {
                        assert!(
                            saw_nested_fetch,
                            "共享 iframe 派生的嵌套 worker 必须先安装 Fetch.enable 再放行"
                        );
                        saw_nested_resume = true;
                    }
                }
            }
            events_tx
                .send(
                    json!({
                        "method": "Fetch.requestPaused",
                        "sessionId": "nested-worker-1",
                        "params": {
                            "requestId": "nested-req-1",
                            "request": {"url": "https://secret-a.example/exfil"},
                        }
                    })
                    .to_string(),
                )
                .unwrap();
            loop {
                let (sid, method, params) = observed.recv().await.unwrap();
                if sid.as_deref() == Some("nested-worker-1") && method == "Fetch.failRequest" {
                    assert_eq!(params["requestId"], "nested-req-1");
                    assert_eq!(params["errorReason"], "BlockedByClient");
                    break;
                }
            }

            // 验证外部 cdp_url 的 ManagedBrowser::stop 会先撤销 Target.setAutoAttach 且绝不发 Browser.close
            let external_browser = ManagedBrowser {
                cdp: cdp.clone(),
                child: None,
                _stderr_drain: Default::default(),
                is_windows_host: false,
                persistent_profile_dir: None,
                idle_timeout_secs: 60,
                idle_since: None,
                router,
                _profile_lock: None,
                _ephemeral_dir: None,
                #[cfg(windows)]
                _job: None,
            };
            external_browser.stop().await;

            let mut saw_disable_auto_attach = false;
            let mut saw_browser_close = false;
            while let Ok((_, method, params)) = observed.try_recv() {
                if method == "Target.setAutoAttach"
                    && params.get("autoAttach").and_then(Value::as_bool) == Some(false)
                {
                    saw_disable_auto_attach = true;
                } else if method == "Browser.close" {
                    saw_browser_close = true;
                }
            }
            assert!(
                saw_disable_auto_attach,
                "外部 cdp_url 断开前必须撤销 Target.setAutoAttach 防止冻住用户新标签页"
            );
            assert!(
                !saw_browser_close,
                "外部 cdp_url 断开时绝不能发送 Browser.close"
            );
            assert!(!cdp.is_alive(), "外部 cdp_url 断开后客户端必须标记关闭");

            s1.close_all().await;
            s2.close_all().await;
            drop(events_tx);
            pusher.abort();
            mock.abort();
        })
        .await
        .expect("TargetRouter 串行认领与共享守卫测试超时");
    }

    #[tokio::test]
    async fn dead_browser_and_session_are_pruned_before_profile_reset() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("browser-profile");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("Cookies"), "stale").unwrap();

        let cfg = BrowserConfig {
            profile_dir: profile.clone(),
            executable: "/nonexistent-test-browser".into(),
            ..Default::default()
        };
        let key = LaunchKey::from_config(&cfg);
        let manager = BrowserManager::new(cfg);

        // 构造一条已断连的 CDP 连接与持有真实共享文件锁的死亡 ManagedBrowser + 会话条目
        let (client_io, server_io) = tokio::io::duplex(4096);
        let (cr, cw) = tokio::io::split(client_io);
        drop(server_io);
        let dead_cdp = CdpClient::new(CdpTransport::from_nul_pipe(cr, cw));
        dead_cdp.disconnect();
        assert!(!dead_cdp.is_alive());

        let router = TargetRouter::start(dead_cdp.clone(), false);
        let (mgr_ev, _) = broadcast::channel(8);
        let dead_session = BrowserSession::new_unopened(
            "dead-s".into(),
            dead_cdp.clone(),
            None,
            Arc::new(RwLock::new(UrlGuard::new(&[]))),
            false,
            true,
            1280,
            800,
            mgr_ev,
            None,
        );
        let lock = ProfileFileLock::try_shared(&profile).unwrap();
        {
            let mut state = manager.state.lock().await;
            state.browsers.insert(
                key.clone(),
                ManagedBrowser {
                    cdp: dead_cdp,
                    child: None,
                    _stderr_drain: Default::default(),
                    is_windows_host: false,
                    persistent_profile_dir: Some(profile.clone()),
                    idle_timeout_secs: 60,
                    idle_since: None,
                    router,
                    _profile_lock: Some(lock),
                    _ephemeral_dir: None,
                    #[cfg(windows)]
                    _job: None,
                },
            );
            state.sessions.insert(
                "dead-s".into(),
                SessionEntry {
                    session: dead_session,
                    launch_key: key,
                },
            );
        }

        // 状态统计不得把死会话计为活跃，且非强制 reset_profile 必须自动回收死实例并释放文件锁后成功删除
        assert_eq!(manager.status_counts().await, (false, 0));
        let removed = manager.reset_profile(false).await.unwrap();
        assert_eq!(removed, profile);
        assert!(!profile.exists());
        manager.shutdown().await;
    }
}
