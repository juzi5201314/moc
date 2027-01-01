use std::sync::Arc;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;

#[cfg(unix)]
use parking_lot::Mutex;
#[cfg(unix)]
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::tools::ToolError;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(windows)]
use crate::limits::BashLimits;

/// 优雅停止进程组的总宽限时长（从发送 SIGTERM 起算，超时后以 SIGKILL 强制终止）。
pub(crate) const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(3);

/// 主进程已退后，轮询进程组清空状态（`kill(-pgid, 0)`）的间隔。
#[cfg(unix)]
const GRACEFUL_POLL_INTERVAL: Duration = Duration::from_millis(10);

#[cfg(windows)]
#[link(name = "ntdll")]
unsafe extern "system" {
    #[link_name = "NtResumeProcess"]
    fn nt_resume_process(process_handle: std::os::windows::io::RawHandle) -> i32;
}

/// 跨平台的进程树句柄：Unix 用独立进程组，Windows 用 Job Object。
/// 用 Arc 包装，完成 future 和 JobManager 终止的是同一组进程。
#[derive(Debug, Clone)]
pub(crate) struct ProcessGroup(Arc<ProcessGroupInner>);

#[derive(Debug)]
enum ProcessGroupInner {
    None,
    #[cfg(unix)]
    Unix(UnixGroup),
    #[cfg(windows)]
    Windows(std::os::windows::io::OwnedHandle),
}

#[cfg(unix)]
#[derive(Debug)]
struct UnixGroup {
    pgid: u32,
    state: Mutex<StopState>,
    #[cfg(target_os = "macos")]
    tracker: std::sync::OnceLock<macos::Tracker>,
    stop_notify: Notify,
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopState {
    /// 正常运行中，未进入优雅停止，也尚未确认进程组退净。
    Running,
    /// 已发送 SIGTERM 进入优雅停止，记录首次进入时刻用于总宽限计时。
    Graceful { started_at: Instant },
    /// 已发送 SIGKILL 强杀，尚未确认进程组彻底清空。
    Forced,
    /// 已确认进程组彻底清空（ESRCH），后续信号与 Drop 均跳过以防 PGID 复用误杀。
    Reaped,
}

impl ProcessGroup {
    #[cfg(target_os = "macos")]
    pub(crate) fn record(pid: i32) -> std::io::Result<libc::proc_bsdinfo> {
        macos::info(pid)?.ok_or_else(|| std::io::Error::other("workspace process exited"))
    }
    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn tracked(&self, pid: i32) -> Option<(u64, u64)> {
        let ProcessGroupInner::Unix(group) = self.0.as_ref() else {
            return None;
        };
        group.tracker.get()?.tracked(pid)
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn identity(pid: i32) -> std::io::Result<Option<(u64, u64)>> {
        macos::info(pid).map(|p| p.map(|info| (info.pbi_start_tvsec, info.pbi_start_tvusec)))
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn track_descendants(&self) -> Result<(), ToolError> {
        let ProcessGroupInner::Unix(group) = self.0.as_ref() else {
            return Err(ToolError::new(
                "E_SANDBOX_UNAVAILABLE",
                "missing process group",
            ));
        };
        let _ = group.tracker.set(macos::Tracker::new(group.pgid)?);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn finish_descendants(&self) -> Result<(), ToolError> {
        if let ProcessGroupInner::Unix(group) = self.0.as_ref()
            && let Some(tracker) = group.tracker.get()
        {
            tracker.finish(group.pgid)?;
            group.mark_reaped();
        }
        Ok(())
    }
    #[cfg(unix)]
    pub(crate) fn new(pid: Option<u32>) -> Result<Self, ToolError> {
        let inner = create_group(pid)?;
        Ok(Self(Arc::new(inner)))
    }

    #[cfg(windows)]
    pub(crate) fn new_windows(limits: Option<BashLimits>) -> Result<Self, ToolError> {
        Ok(Self(Arc::new(ProcessGroupInner::Windows(
            create_windows_job(limits, false)?,
        ))))
    }

    #[cfg(windows)]
    pub(crate) fn new_worker() -> Result<Self, ToolError> {
        Ok(Self(Arc::new(ProcessGroupInner::Windows(
            create_windows_job(None, true)?,
        ))))
    }

    #[cfg(windows)]
    pub(crate) fn for_suspended_spawn(
        command: &mut tokio::process::Command,
        limits: Option<BashLimits>,
    ) -> Result<Self, ToolError> {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

        let group = Self::new_windows(limits)?;
        command.as_std_mut().creation_flags(CREATE_SUSPENDED);
        Ok(group)
    }

    #[cfg(windows)]
    pub(crate) fn assign_running_process(
        &self,
        process_handle: std::os::windows::io::RawHandle,
    ) -> Result<(), ToolError> {
        let ProcessGroupInner::Windows(job) = self.0.as_ref() else {
            return Err(ToolError::new(
                "E_BASH_SPAWN",
                "Windows Job Object is not initialized",
            ));
        };
        assign_windows_job(job, process_handle)
    }

    #[cfg(windows)]
    pub(crate) fn assign_and_resume_suspended_process(
        &self,
        process_handle: std::os::windows::io::RawHandle,
    ) -> Result<(), ToolError> {
        self.assign_running_process(process_handle)?;
        // SAFETY: 子进程以 CREATE_SUSPENDED 启动且已加入 Job，句柄仍由 Tokio 子进程持有。
        let status = unsafe { nt_resume_process(process_handle) };
        if status < 0 {
            if let ProcessGroupInner::Windows(job) = self.0.as_ref() {
                let _ = kill_windows(job);
            }
            let _ = wait_windows_process(process_handle);
            return Err(ToolError::new(
                "E_BASH_SPAWN",
                format!("failed to resume the Windows child process: NTSTATUS {status:#x}"),
            ));
        }
        Ok(())
    }

    /// 优雅停止进程组：Unix 发送 SIGTERM 并启动宽限计时，Windows 等价于 `kill_force()`。
    pub(crate) fn terminate_graceful(&self) -> Result<(), ToolError> {
        match self.0.as_ref() {
            ProcessGroupInner::None => Ok(()),
            #[cfg(unix)]
            ProcessGroupInner::Unix(group) => group.terminate_graceful(),
            #[cfg(windows)]
            ProcessGroupInner::Windows(job) => kill_windows(job),
        }
    }

    /// 强制终止进程组：Unix 发送 SIGKILL，Windows 终止 Job Object。
    pub(crate) fn kill_force(&self) -> Result<(), ToolError> {
        self.0.kill_force()
    }

    pub(super) fn is_graceful(&self) -> bool {
        match self.0.as_ref() {
            #[cfg(unix)]
            ProcessGroupInner::Unix(group) => {
                matches!(*group.state.lock(), StopState::Graceful { .. })
            }
            _ => false,
        }
    }

    pub(super) fn is_forced_or_reaped(&self) -> bool {
        match self.0.as_ref() {
            #[cfg(unix)]
            ProcessGroupInner::Unix(group) => {
                matches!(*group.state.lock(), StopState::Forced | StopState::Reaped)
            }
            _ => false,
        }
    }

    #[cfg_attr(not(unix), allow(unused_variables))]
    pub(super) fn graceful_remaining(&self, grace: Duration) -> Option<Duration> {
        match self.0.as_ref() {
            #[cfg(unix)]
            ProcessGroupInner::Unix(group) => group.graceful_remaining(grace),
            _ => None,
        }
    }

    #[cfg_attr(not(unix), allow(unused_variables))]
    pub(super) fn graceful_expired(&self, grace: Duration) -> bool {
        self.graceful_remaining(grace)
            .is_some_and(|remaining| remaining.is_zero())
    }

    /// 异步等待优雅停止宽限到期；若未进入优雅停止或已提前强杀/退净则持续挂起。
    #[cfg_attr(not(unix), allow(unused_variables))]
    pub(super) async fn wait_graceful_deadline(&self, grace: Duration) {
        match self.0.as_ref() {
            #[cfg(unix)]
            ProcessGroupInner::Unix(group) => group.wait_graceful_deadline(grace).await,
            _ => std::future::pending::<()>().await,
        }
    }

    /// 主进程已退且处于优雅停止态时，异步轮询直到进程组彻底清空（ESRCH）或宽限到期强杀。
    #[cfg_attr(not(unix), allow(unused_variables))]
    pub(super) async fn wait_graceful_exit_async(&self, grace: Duration) -> Result<(), ToolError> {
        match self.0.as_ref() {
            #[cfg(unix)]
            ProcessGroupInner::Unix(group) => group.wait_graceful_exit_async(grace).await,
            _ => Ok(()),
        }
    }

    /// 主进程已退且处于优雅停止态时，在阻塞线程内轮询直到进程组彻底清空、被取消或宽限到期强杀。
    #[cfg_attr(not(unix), allow(unused_variables))]
    pub(super) fn wait_graceful_exit_blocking(
        &self,
        grace: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), ToolError> {
        match self.0.as_ref() {
            #[cfg(unix)]
            ProcessGroupInner::Unix(group) => group.wait_graceful_exit_blocking(grace, cancel),
            _ => Ok(()),
        }
    }

    /// 若已确认进程组彻底清空（ESRCH），则标记为已回收，避免后续 Drop 重复发 SIGKILL。
    pub(super) fn mark_reaped_if_empty(&self) {
        #[cfg(unix)]
        if let ProcessGroupInner::Unix(group) = self.0.as_ref() {
            group.mark_reaped_if_empty();
        }
    }
}

impl ProcessGroupInner {
    fn kill_force(&self) -> Result<(), ToolError> {
        match self {
            Self::None => Ok(()),
            #[cfg(unix)]
            Self::Unix(group) => group.kill_force(),
            #[cfg(windows)]
            Self::Windows(job) => kill_windows(job),
        }
    }
}

#[cfg(unix)]
impl Drop for ProcessGroupInner {
    fn drop(&mut self) {
        let Self::Unix(group) = self else {
            return;
        };
        // 仅在尚未确认进程组退净时强制终止，防止异常丢弃造成孤儿进程泄漏。
        if *group.state.lock() == StopState::Reaped {
            return;
        }
        if let Err(error) = group.kill_force() {
            tracing::warn!(%error, "回收进程组失败");
        }
    }
}

#[cfg(unix)]
impl UnixGroup {
    fn signal(&self, signal: i32) -> Result<bool, ToolError> {
        #[cfg(target_os = "macos")]
        if let Some(tracker) = self.tracker.get() {
            return tracker.signal(self.pgid, signal);
        }
        send_signal_unix(self.pgid, signal)
    }

    fn alive(&self) -> bool {
        #[cfg(target_os = "macos")]
        if let Some(tracker) = self.tracker.get() {
            return tracker.signal(self.pgid, 0).unwrap_or(true);
        }
        group_alive_unix(self.pgid)
    }
    fn new(pgid: u32) -> Self {
        Self {
            pgid,
            #[cfg(target_os = "macos")]
            tracker: Default::default(),
            state: Mutex::new(StopState::Running),
            stop_notify: Notify::new(),
        }
    }

    fn terminate_graceful(&self) -> Result<(), ToolError> {
        let mut state = self.state.lock();
        match *state {
            // 幂等：不重置既有优雅停止的起始时刻，也不覆盖已强杀或已退净状态。
            StopState::Graceful { .. } | StopState::Forced | StopState::Reaped => return Ok(()),
            StopState::Running => {}
        }
        // 在锁内先记录起始时间并投递 SIGTERM，确保子进程瞬间退出时 completion 必能看见 Graceful 态。
        let started_at = Instant::now();
        match self.signal(libc::SIGTERM) {
            Ok(true) => {
                *state = StopState::Graceful { started_at };
                drop(state);
                self.stop_notify.notify_waiters();
                Ok(())
            }
            Ok(false) => {
                *state = StopState::Reaped;
                drop(state);
                self.stop_notify.notify_waiters();
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    fn kill_force(&self) -> Result<(), ToolError> {
        let mut state = self.state.lock();
        if *state == StopState::Reaped {
            return Ok(());
        }
        match self.signal(libc::SIGKILL) {
            Ok(true) => {
                *state = StopState::Forced;
                drop(state);
                self.stop_notify.notify_waiters();
                Ok(())
            }
            Ok(false) => {
                *state = StopState::Reaped;
                drop(state);
                self.stop_notify.notify_waiters();
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    fn graceful_remaining(&self, grace: Duration) -> Option<Duration> {
        match *self.state.lock() {
            StopState::Graceful { started_at } => Some(grace.saturating_sub(started_at.elapsed())),
            StopState::Running | StopState::Forced | StopState::Reaped => None,
        }
    }

    fn mark_reaped(&self) {
        *self.state.lock() = StopState::Reaped;
        self.stop_notify.notify_waiters();
    }

    fn mark_reaped_if_empty(&self) {
        if *self.state.lock() != StopState::Reaped && !self.alive() {
            self.mark_reaped();
        }
    }

    async fn wait_graceful_deadline(&self, grace: Duration) {
        loop {
            // 先注册通知再读状态，防止错过并发 terminate_graceful 的唤醒。
            let notified = self.stop_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let current = *self.state.lock();
            match current {
                StopState::Graceful { started_at } => {
                    let remaining = grace.saturating_sub(started_at.elapsed());
                    if remaining.is_zero() {
                        return;
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(remaining) => {
                            if matches!(*self.state.lock(), StopState::Graceful { .. }) {
                                return;
                            }
                        }
                        _ = &mut notified => {}
                    }
                }
                StopState::Running => {
                    notified.await;
                }
                StopState::Forced | StopState::Reaped => {
                    std::future::pending::<()>().await;
                }
            }
        }
    }

    async fn wait_graceful_exit_async(&self, grace: Duration) -> Result<(), ToolError> {
        loop {
            let notified = self.stop_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let current = *self.state.lock();
            let StopState::Graceful { started_at } = current else {
                return Ok(());
            };
            if !self.alive() {
                self.mark_reaped();
                return Ok(());
            }
            let remaining = grace.saturating_sub(started_at.elapsed());
            if remaining.is_zero() {
                self.kill_force()?;
                return Ok(());
            }
            let wait_for = remaining.min(GRACEFUL_POLL_INTERVAL);
            tokio::select! {
                _ = tokio::time::sleep(wait_for) => {}
                _ = &mut notified => {}
            }
        }
    }

    fn wait_graceful_exit_blocking(
        &self,
        grace: Duration,
        cancel: &CancellationToken,
    ) -> Result<(), ToolError> {
        loop {
            let started_at = match *self.state.lock() {
                StopState::Graceful { started_at } => started_at,
                StopState::Running | StopState::Forced | StopState::Reaped => return Ok(()),
            };
            if !self.alive() {
                self.mark_reaped();
                return Ok(());
            }
            if cancel.is_cancelled() || started_at.elapsed() >= grace {
                self.kill_force()?;
                return Ok(());
            }
            let remaining = grace.saturating_sub(started_at.elapsed());
            std::thread::sleep(remaining.min(GRACEFUL_POLL_INTERVAL));
        }
    }
}

#[cfg(unix)]
fn create_group(pid: Option<u32>) -> Result<ProcessGroupInner, ToolError> {
    Ok(pid.map_or(ProcessGroupInner::None, |pid| {
        ProcessGroupInner::Unix(UnixGroup::new(pid))
    }))
}

#[cfg(unix)]
fn pgid_target(pid: u32) -> Result<libc::pid_t, ToolError> {
    let pid = libc::pid_t::try_from(pid)
        .map_err(|_| ToolError::new("E_BASH_KILL", "child-process PID exceeds the system range"))?;
    if pid <= 1 {
        return Err(ToolError::new("E_BASH_KILL", "invalid child process group"));
    }
    Ok(-pid)
}

#[cfg(all(unix, test))]
#[test]
fn native_process_group_cannot_signal_all_processes() {
    assert!(pgid_target(0).is_err());
    assert!(pgid_target(1).is_err());
    assert!(pgid_target(u32::MAX).is_err());
    assert_eq!(pgid_target(2).unwrap(), -2);
}

/// 向进程组 `-pgid` 发送信号；返回 `Ok(true)` 表示已投递，`Ok(false)` 表示进程组已不存在（ESRCH）。
#[cfg(unix)]
fn send_signal_unix(pid: u32, signal: libc::c_int) -> Result<bool, ToolError> {
    let target = pgid_target(pid)?;
    // SAFETY: 每条命令独占进程组；负 PID 只指向该命令及其子孙进程。
    let result = unsafe { libc::kill(target, signal) };
    if result != 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            return Ok(false);
        }
        return Err(ToolError::new("E_BASH_KILL", error.to_string()));
    }
    Ok(true)
}

#[cfg(unix)]
fn group_alive_unix(pid: u32) -> bool {
    let Ok(target) = pgid_target(pid) else {
        return false;
    };
    // SAFETY: 信号 0 不实际投递信号，仅探测负 PID 对应进程组是否仍有存活成员。
    let result = unsafe { libc::kill(target, 0) };
    if result == 0 {
        return true;
    }
    // 仅 ESRCH 确认进程组彻底清空；EPERM 等错误说明组内仍有进程存在。
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(windows)]
fn create_windows_job(
    limits: Option<BashLimits>,
    worker: bool,
) -> Result<std::os::windows::io::OwnedHandle, ToolError> {
    use std::mem::size_of;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };

    // SAFETY: 传入空属性和空名称，创建匿名 Job Object。
    let raw_job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw_job.is_null() {
        return Err(ToolError::new(
            "E_BASH_SPAWN",
            format!(
                "failed to create Windows Job Object: {}",
                std::io::Error::last_os_error()
            ),
        ));
    }
    // SAFETY: CreateJobObjectW 返回的非空句柄由当前线程独占，交给 OwnedHandle 接管。
    let job = unsafe { OwnedHandle::from_raw_handle(raw_job) };
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if worker {
        // 只允许启动器和目标 Worker，禁止目标再派生第三个进程。
        info.BasicLimitInformation.LimitFlags |=
            windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
        info.BasicLimitInformation.ActiveProcessLimit = 2;
    }
    // SAFETY: info 在本地存活，指针与长度覆盖完整结构体。
    let configured = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&info).cast::<std::ffi::c_void>(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if configured == 0 {
        return Err(ToolError::new(
            "E_BASH_SPAWN",
            format!(
                "failed to configure Windows Job Object: {}",
                std::io::Error::last_os_error()
            ),
        ));
    }
    if let Some(limits) = limits
        && let Err(error) = apply_cpu_limit(&job, limits)
    {
        tracing::warn!(%error, "Windows CPU 限速设置失败；本次命令将在不限速下执行");
    }
    Ok(job)
}

/// CPU 硬限速：`CpuRate` 是占全部逻辑处理器时间的 1/100 百分比。
#[cfg(windows)]
fn apply_cpu_limit(
    job: &std::os::windows::io::OwnedHandle,
    limits: BashLimits,
) -> Result<(), ToolError> {
    use std::mem::size_of;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::{
        JOB_OBJECT_CPU_RATE_CONTROL_ENABLE, JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
        JOBOBJECT_CPU_RATE_CONTROL_INFORMATION, JobObjectCpuRateControlInformation,
        SetInformationJobObject,
    };

    let total = std::thread::available_parallelism().map_or(1, |value| value.get());
    let Some(rate) = crate::limits::windows_cpu_rate(limits, total) else {
        return Ok(());
    };
    let mut info = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION::default();
    info.ControlFlags = JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP;
    // 写 union 字段不需要 unsafe；CpuRate 是 Copy 值，不涉及析构。
    info.Anonymous.CpuRate = rate;
    // SAFETY: info 在本地存活，指针与长度覆盖完整结构体。
    let configured = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectCpuRateControlInformation,
            std::ptr::from_ref(&info).cast::<std::ffi::c_void>(),
            size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
        )
    };
    if configured == 0 {
        return Err(ToolError::new(
            "E_BASH_LIMITS",
            format!(
                "failed to apply the Windows CPU rate limit: {}",
                std::io::Error::last_os_error()
            ),
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn assign_windows_job(
    job: &std::os::windows::io::OwnedHandle,
    process_handle: std::os::windows::io::RawHandle,
) -> Result<(), ToolError> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;

    // SAFETY: 两个句柄在调用期间均有效，调用只修改 Job Object 归属。
    let assigned = unsafe { AssignProcessToJobObject(job.as_raw_handle(), process_handle) };
    if assigned == 0 {
        let error = std::io::Error::last_os_error();
        terminate_unassigned_process(process_handle);
        return Err(ToolError::new(
            "E_BASH_SPAWN",
            format!("failed to add the child process to the Windows Job Object: {error}"),
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn wait_windows_process(process_handle: std::os::windows::io::RawHandle) -> Result<(), ToolError> {
    use windows_sys::Win32::System::Threading::WaitForSingleObject;

    // SAFETY: CreateProcess 返回的句柄可等待，5 秒上限用于失败清理。
    let wait = unsafe { WaitForSingleObject(process_handle, 5_000) };
    if wait != 0 {
        return Err(ToolError::new(
            "E_BASH_SPAWN",
            format!("failed waiting for the Windows child process to exit: {wait}"),
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn terminate_unassigned_process(process_handle: std::os::windows::io::RawHandle) {
    use windows_sys::Win32::System::Threading::TerminateProcess;

    // SAFETY: process_handle 是仍由调用者持有的子进程句柄。
    if unsafe { TerminateProcess(process_handle, 1) } == 0 {
        tracing::warn!(
            error = %std::io::Error::last_os_error(),
            "创建 Windows Job Object 失败，且无法终止子进程"
        );
        return;
    }
    if let Err(error) = wait_windows_process(process_handle) {
        tracing::warn!(%error, "创建 Windows Job Object 失败，且没能及时回收子进程");
    }
}

#[cfg(windows)]
fn kill_windows(job: &std::os::windows::io::OwnedHandle) -> Result<(), ToolError> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::TerminateJobObject;

    // SAFETY: job 由当前进程持有，终止操作只作用于该 Job Object。
    let terminated = unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
    if terminated == 0 {
        return Err(ToolError::new(
            "E_BASH_KILL",
            format!(
                "failed to terminate the Windows Job Object: {}",
                std::io::Error::last_os_error()
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ProcessGroup;

    #[cfg(unix)]
    #[test]
    fn empty_unix_group_is_safe_to_kill() {
        let group = ProcessGroup::new(None).unwrap();
        group.terminate_graceful().unwrap();
        group.kill_force().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn empty_windows_job_can_be_created_and_dropped() {
        drop(ProcessGroup::new_windows(None).unwrap());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn suspended_windows_process_waits_before_running() {
        let directory = tempfile::tempdir().expect("临时目录");
        let marker = directory.path().join("started.txt");
        let mut command = tokio::process::Command::new(
            std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into()),
        );
        command
            .args(["/D", "/S", "/C"])
            .arg(format!("echo ready > \"{}\"", marker.display()));
        let _group = ProcessGroup::for_suspended_spawn(&mut command, None).expect("创建暂停子进程");
        let mut child = command.spawn().expect("启动暂停子进程");

        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert!(!marker.exists());
        let handle = child.raw_handle().expect("子进程句柄");
        // SAFETY: 测试子进程仍由 Tokio 子进程持有且保持暂停状态。
        let status = unsafe { super::nt_resume_process(handle) };
        assert!(status >= 0, "恢复子进程失败：{status:#x}");
        assert!(child.wait().await.expect("等待子进程").success());
        assert!(marker.exists());
    }
}
