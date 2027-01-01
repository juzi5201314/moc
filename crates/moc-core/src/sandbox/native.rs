//! macOS 和 Windows 的两阶段启动。仅受信入口接收控制帧，标准流始终留给目标程序。
use super::{SandboxPolicy, SandboxScratch, ShellNetwork, WrappedCommand};
use crate::{limits::BashLimits, tools::ToolError};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[cfg(target_os = "macos")]
use super::macos as platform;
#[cfg(windows)]
use super::windows as platform;
pub(super) mod failure;
mod probe;
pub(crate) mod worker;
#[cfg(target_os = "macos")]
pub(crate) use platform::broker::requested as delegated;
pub(super) use probe::support;

pub(super) const ENTRY: &str = "--moc-workspace";
pub(super) const TIMEOUT: Duration = Duration::from_secs(8);
pub(super) const MAX_REQUEST: usize = 4 * 1024 * 1024;
pub(super) const NETWORKS: [ShellNetwork; 3] = [
    ShellNetwork::Open,
    ShellNetwork::Off,
    ShellNetwork::Loopback,
];

#[cfg(windows)]
pub(super) fn authorize_terminal(
    stream: &mut (impl Read + Write),
    request: &Request,
) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(request)?;
    anyhow::ensure!(bytes.len() <= MAX_REQUEST);
    failure::ready(stream, "terminal launcher handshake")?;
    stream.write_all(&(bytes.len() as u32).to_le_bytes())?;
    stream.write_all(&bytes)?;
    failure::ready(stream, "terminal policy validation")?;
    stream.write_all(&[GO])?;
    let mut reply = [0];
    stream.read_exact(&mut reply)?;
    if reply == [FAILED] {
        anyhow::bail!(failure::receive(stream)?);
    }
    anyhow::ensure!(
        reply == [STARTED],
        "terminal launcher lost after authorization"
    );
    Ok(())
}
pub(super) const READY: u8 = 1;
const GO: u8 = 2;
pub(super) const STARTED: u8 = 3;
#[cfg(windows)]
pub(super) const BROKER_FAILED: u8 = 5;
const FAILED: u8 = 4;

pub(super) fn unavailable(reason: impl std::fmt::Display) -> ToolError {
    ToolError::new("E_SANDBOX_UNAVAILABLE", reason.to_string())
}

/// 持有文件直到创建完成。Windows 不共享写入和删除，Unix 在放行点复核路径所指的对象。
#[derive(Debug)]
pub(crate) struct Image {
    pub(crate) path: PathBuf,
    file: File,
}

impl Image {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let path = path.canonicalize()?;
        let mut opts = File::options();
        opts.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            opts.share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ);
        }
        let file = opts.open(&path)?;
        if !file.metadata()?.is_file() || path.to_str().is_none() {
            return Err(io::Error::other("invalid application path"));
        }
        Ok(Self { path, file })
    }

    fn id(&self) -> io::Result<(u64, u64)> {
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = self.file.metadata()?;
            Ok((meta.dev(), meta.ino()))
        }
        #[cfg(windows)]
        platform::file_id(&self.file)
    }

    pub(crate) fn matches(&self, path: &Path) -> io::Result<()> {
        let current = Self::open(path)?;
        if current.path != self.path || current.id()? != self.id()? {
            return Err(io::Error::other("application changed since authorization"));
        }
        Ok(())
    }
}

static LAUNCHER: OnceLock<Image> = OnceLock::new();

pub fn register_launcher() -> io::Result<()> {
    let image = Image::open(&std::env::current_exe()?)?;
    let _ = LAUNCHER.set(image);
    Ok(())
}

pub(super) fn executable() -> io::Result<&'static Path> {
    #[cfg(test)]
    if LAUNCHER.get().is_none()
        && let Some(path) = std::env::var_os("MOC_TEST_LAUNCHER")
    {
        let _ = LAUNCHER.set(Image::open(Path::new(&path))?);
    }
    let image = LAUNCHER
        .get()
        .ok_or_else(|| io::Error::other("workspace launcher not registered"))?;
    image.matches(&image.path)?;
    Ok(&image.path)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
    pub worker: bool,
    #[cfg(target_os = "macos")]
    pub delegated: Option<platform::Rules>,
    #[cfg(windows)]
    pub limits: Option<BashLimits>,
    #[cfg(windows)]
    pub rules: platform::Plan,
    #[cfg(windows)]
    pub cmd: bool,
}

pub(crate) struct Launch {
    channel: platform::Channel,
    request: Vec<u8>,
    image: Image,
    cwd: super::Directory,
    _scratch: Option<Arc<SandboxScratch>>,
    grants: Vec<(PathBuf, super::Access)>,
    #[cfg(target_os = "macos")]
    host: Option<platform::broker::Host>,
}

impl Launch {
    pub(crate) fn prepare(
        wrapped: WrappedCommand,
        cwd: &Path,
        policy: &SandboxPolicy,
        limits: Option<BashLimits>,
        proxy: &moc_network::Route,
        user: Option<&BTreeMap<String, String>>,
    ) -> Result<(Command, Self), ToolError> {
        let env = environment(policy, proxy, user, wrapped.envs)?;
        let args = wrapped
            .args
            .into_iter()
            .map(text)
            .collect::<Result<_, _>>()?;
        Self::build(
            policy,
            Path::new(&wrapped.program),
            args,
            env,
            cwd,
            false,
            limits,
        )
    }

    pub(super) fn build(
        policy: &SandboxPolicy,
        program: &Path,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        cwd: &Path,
        worker: bool,
        _limits: Option<BashLimits>,
    ) -> Result<(Command, Self), ToolError> {
        let entry = executable().map_err(unavailable)?;
        let image = Image::open(program).map_err(unavailable)?;
        let cwd = super::Directory::capture(cwd)
            .ok_or_else(|| unavailable("invalid working directory"))?;
        if !worker
            && (policy.path_decision(&cwd.resolved, super::Access::Read, true)
                != super::Decision::Allow
                || policy.denied(&image.path, super::Access::Read))
        {
            return Err(unavailable(
                "application or working directory is not readable",
            ));
        }
        let grants = Self::grants(policy);
        #[cfg(target_os = "macos")]
        let mut env = env;
        #[cfg(target_os = "macos")]
        let (mut command, host, delegated) =
            platform::broker::prepare(policy, &image.path, entry, worker, &mut env)?;
        #[cfg(windows)]
        let rules = platform::Plan::build(policy, &image.path, entry, worker)?;
        #[cfg(windows)]
        let mut command = platform::command(entry, &rules)?;
        command.arg(ENTRY).arg(std::process::id().to_string());
        let channel = platform::Channel::prepare(&mut command).map_err(unavailable)?;
        let request = Request {
            program: image.path.clone(),
            args,
            env,
            cwd: cwd.resolved.clone(),
            worker,
            #[cfg(target_os = "macos")]
            delegated,
            #[cfg(windows)]
            limits: _limits,
            #[cfg(windows)]
            rules,
            #[cfg(windows)]
            cmd: crate::shell::kind_for(&image.path) == crate::shell::ShellKind::Cmd,
        };
        let request = serde_json::to_vec(&request).map_err(unavailable)?;
        if request.len() > MAX_REQUEST {
            return Err(unavailable("workspace launch request too large"));
        }
        Ok((
            command,
            Self {
                channel,
                request,
                image,
                cwd,
                _scratch: policy.scratch.clone(),
                grants,
                #[cfg(target_os = "macos")]
                host,
            },
        ))
    }

    fn grants(policy: &SandboxPolicy) -> Vec<(PathBuf, super::Access)> {
        policy
            .roots(true)
            .into_iter()
            .map(|root| (root.path.to_owned(), root.access))
            .collect()
    }

    pub(crate) fn confirm(
        &mut self,
        policy: &SandboxPolicy,
        cancel: &CancellationToken,
        pid: Option<u32>,
    ) -> Result<(), ToolError> {
        if cancel.is_cancelled() || policy.cancelled() {
            return Err(ToolError::permission_changed());
        }
        let pid = pid.ok_or_else(|| unavailable("missing launcher PID"))?;
        let mut stream = self
            .channel
            .connect(pid)
            .map_err(|e| unavailable(format!("launcher control channel: {e}")))?;
        failure::ready(&mut stream, "workspace launcher handshake").map_err(unavailable)?;
        platform::verify_peer(pid, executable().map_err(unavailable)?).map_err(unavailable)?;
        #[cfg(target_os = "macos")]
        if let Some(host) = self.host.take() {
            host.start(pid)
                .map_err(|e| unavailable(format!("start Seatbelt broker: {e}")))?;
        }
        stream
            .write_all(&(self.request.len() as u32).to_le_bytes())
            .map_err(unavailable)?;
        stream.write_all(&self.request).map_err(unavailable)?;
        failure::ready(&mut stream, "workspace policy validation").map_err(unavailable)?;
        let _guard = policy.begin_launch()?;
        executable().map_err(unavailable)?;
        self.image.matches(&self.image.path).map_err(unavailable)?;
        // 重新解析宿主目录身份；准备期间失效的工具目录不能继续沿用已编译的授权。
        if !self.cwd.active()
            || Self::grants(policy) != self.grants
            || cancel.is_cancelled()
            || policy.cancelled()
        {
            return Err(ToolError::permission_changed());
        }
        stream.write_all(&[GO]).map_err(unavailable)?;
        let mut reply = [0];
        match stream.read_exact(&mut reply) {
            Ok(()) if reply == [STARTED] => Ok(()),
            #[cfg(windows)]
            Ok(()) if reply == [BROKER_FAILED] => {
                Err(unavailable(moc_i18n::t!("core.sandbox.broker_failed")))
            }
            Ok(()) if reply == [FAILED] => Err(unavailable(
                failure::receive(&mut stream)
                    .unwrap_or_else(|e| format!("launcher error frame: {e}")),
            )),
            result => {
                let reason = match result {
                    Ok(()) => format!("unexpected launcher response {}", reply[0]),
                    Err(error) => error.to_string(),
                };
                Err(ToolError::new(
                    "E_SANDBOX_START_UNKNOWN",
                    format!(
                        "Launcher lost after authorization: {reason}. The command may have run; do not retry automatically."
                    ),
                ))
            }
        }
    }
}

pub(super) fn read_request<T: serde::de::DeserializeOwned>(
    stream: &mut impl Read,
) -> anyhow::Result<T> {
    let mut size = [0; 4];
    stream.read_exact(&mut size)?;
    let len = u32::from_le_bytes(size) as usize;
    anyhow::ensure!(len <= MAX_REQUEST, "invalid workspace request length");
    let mut payload = vec![0; len];
    stream.read_exact(&mut payload)?;
    Ok(serde_json::from_slice(&payload)?)
}
/// 在初始化插件、配置与异步运行时之前调用。目标的退出码和启动状态走不同通道。
pub fn dispatch_launcher() -> anyhow::Result<Option<i32>> {
    let mut args = std::env::args_os().skip(1);
    let Some(first) = args.next() else {
        return Ok(None);
    };
    #[cfg(windows)]
    if first == platform::broker::ENTRY {
        return platform::broker::run().map(Some);
    }
    if first == probe::ENTRY {
        return probe::run(args).map(Some);
    }
    #[cfg(target_os = "macos")]
    if first == platform::broker::ENTRY {
        let parent = text_arg(args.next())?.parse()?;
        let host = platform::accept(parent, text_arg(args.next())?)?;
        let (request, stream) = platform::broker::receive(host)?;
        return run_target(request, stream);
    }
    if first != ENTRY {
        return Ok(None);
    }
    let parent = text_arg(args.next())?.parse()?;
    let mut stream = platform::accept(parent, text_arg(args.next())?)?;
    stream.write_all(&[READY])?;
    let request: Request = read_request(&mut stream)?;
    anyhow::ensure!(request.program.is_absolute() && request.cwd.is_absolute());
    #[cfg(target_os = "macos")]
    let request = {
        let mut request = request;
        if let Some(rules) = request.delegated.take() {
            return platform::broker::proxy(request, rules, stream).map(Some);
        }
        anyhow::ensure!(
            !request.worker,
            "worker requires direct exec or host delegation"
        );
        if let Some(endpoint) = request.env.get_mut(platform::broker::ENV) {
            *endpoint = format!("{}:{endpoint}", std::process::id());
        }
        request
    };
    #[cfg(windows)]
    if matches!(request.rules, platform::Plan::Nested { .. }) {
        stream.write_all(&[READY])?;
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        anyhow::ensure!(byte == [GO]);
        return platform::broker::proxy(request, &mut stream).map(Some);
    }
    run_target(request, stream)
}

fn run_target(request: Request, mut stream: impl Read + Write) -> anyhow::Result<Option<i32>> {
    #[cfg(target_os = "macos")]
    let worker = request.worker;
    let target = match platform::prepare_target(request) {
        Ok(target) => target,
        Err(error) => {
            failure::send(
                &mut stream,
                &format!("workspace policy validation: {error:#}"),
            )?;
            return Ok(Some(125));
        }
    };
    stream.write_all(&[READY])?;
    let mut byte = [0];
    stream.read_exact(&mut byte)?;
    anyhow::ensure!(byte == [GO]);
    #[cfg(target_os = "macos")]
    if worker {
        // Worker 不允许 fork；真正可用还需通过独立的 Worker 就绪握手。
        use std::os::unix::process::CommandExt;
        stream.write_all(&[STARTED])?;
        drop(stream);
        let mut target = target;
        return Err(target.exec().into());
    }
    let child = match platform::spawn(target) {
        Ok(child) => child,
        Err(error) => {
            #[cfg(windows)]
            let error = platform::sdk_error(&error);
            failure::send(
                &mut stream,
                &format!("restricted process creation: {error}"),
            )?;
            return Ok(Some(125));
        }
    };
    stream.write_all(&[STARTED])?;
    drop(stream);
    platform::wait(child).map(Some)
}

fn text_arg(arg: Option<OsString>) -> anyhow::Result<String> {
    arg.and_then(|s| s.into_string().ok())
        .ok_or_else(|| anyhow::anyhow!("invalid launch argument"))
}

fn text(s: OsString) -> Result<String, ToolError> {
    s.into_string()
        .map_err(|_| unavailable("invalid Unicode in workspace launch request"))
}

fn environment(
    policy: &SandboxPolicy,
    proxy: &moc_network::Route,
    user: Option<&BTreeMap<String, String>>,
    forced: Vec<(OsString, OsString)>,
) -> Result<BTreeMap<String, String>, ToolError> {
    let name = |key: String| {
        if cfg!(windows) {
            key.to_uppercase()
        } else {
            key
        }
    };
    let mut env = BTreeMap::new();
    for (k, v) in moc_shared::environment::vars() {
        env.insert(name(text(k)?), text(v)?);
    }
    for (k, v) in proxy.env() {
        let key = name(k.into());
        if let Some(v) = v {
            env.insert(key, v.into());
        } else {
            env.remove(&key);
        }
    }
    if let Some(user) = user {
        for (k, v) in user {
            env.insert(name(k.clone()), v.clone());
        }
    }
    for (k, v) in forced {
        let key = name(text(k)?);
        if env.contains_key(&key) && policy.cache_default(&key) {
            continue;
        }
        env.insert(key, text(v)?);
    }
    for k in ["ENV", "BASH_ENV", "MOC_PTC_WORKER_ABI", "MOC_LANDLOCK_FD"] {
        env.remove(k);
    }
    if env
        .iter()
        .any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0'))
    {
        return Err(unavailable("invalid environment variable"));
    }
    Ok(env)
}
