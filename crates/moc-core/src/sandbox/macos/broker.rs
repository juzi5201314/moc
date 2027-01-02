//! 普通工作区按命令提供一层委托。宿主只接收结构化权限，始终通过新的 Seatbelt 启动同一映像。
//! 命令、环境、标准流及授权握手只在两个受限进程之间交接。
use super::{profile::Rules, timed};
use crate::{
    sandbox::{
        SandboxPolicy, ShellNetwork,
        native::{self, MAX_REQUEST, Request},
    },
    tools::ToolError,
};
use anyhow::Context;
use std::{
    env,
    io::{self, Read, Write},
    os::{
        fd::AsFd,
        unix::{net::UnixStream, process::ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
};
use uuid::Uuid;

mod host;
mod identity;
mod streams;
pub(in crate::sandbox) use host::Host;
use identity::{Process, peer_pid};

pub(in crate::sandbox) const ENV: &str = "MOC_SEATBELT_BROKER";
pub(in crate::sandbox) const ENTRY: &str = "--moc-seatbelt-child";
const PROBE: u8 = 1;
const SPAWN: u8 = 2;

pub(crate) fn requested() -> bool {
    env::var_os(ENV).is_some()
}

pub(in crate::sandbox) fn prepare(
    policy: &SandboxPolicy,
    program: &Path,
    entry: &Path,
    worker: bool,
    env: &mut std::collections::BTreeMap<String, String>,
) -> Result<(Command, Option<Host>, Option<Rules>), ToolError> {
    env.remove(ENV);
    let rules = Rules::capture(policy, program, entry, worker)?;
    if let Some(endpoint) = std::env::var_os(ENV) {
        // 代理只继承原有 Seatbelt 和受信控制参数，不在此处运行目标。
        let mut proxy = Command::new(entry);
        proxy.env_clear().env(ENV, endpoint).current_dir("/");
        return Ok((proxy, None, Some(rules)));
    }
    if !worker && policy.mode == moc_protocol::SessionPermission::Workspace {
        let scratch = policy.scratch()?;
        match host::Socket::bind(scratch.root()) {
            Ok(socket) => {
                let profile = rules.render(entry, Some(&socket.path))?;
                env.insert(ENV.into(), socket.endpoint());
                return Ok((
                    super::command(entry, &profile)?,
                    Some(Host { socket, rules }),
                    None,
                ));
            }
            Err(error) => {
                // 入口不可用只影响嵌套；外层仍按完整的 Seatbelt 策略启动。
                env.insert(ENV.into(), format!("unavailable={error}"));
            }
        }
    }
    Ok((
        super::command(entry, &rules.render(entry, None)?)?,
        None,
        None,
    ))
}

struct Connection {
    pipe: UnixStream,
    path: PathBuf,
    network: ShellNetwork,
}

fn connect() -> anyhow::Result<Connection> {
    anyhow::ensure!(
        identity::sandboxed()?,
        "broker requires an inherited Seatbelt profile"
    );
    let value = env::var(ENV)?;
    let mut parts = value.splitn(4, ':');
    let mut next = || parts.next().context("incomplete workspace broker endpoint");
    let root = Process::capture(next()?.parse()?)?;
    let address = next()?;
    if let Some(reason) = address.strip_prefix("unavailable=") {
        anyhow::bail!("outer Seatbelt broker: {reason}");
    }
    let host: u32 = address.parse()?;
    let proof = Uuid::parse_str(next()?)?;
    let path = PathBuf::from(next()?);
    anyhow::ensure!(path.is_absolute(), "invalid broker path");
    root.image(&env::current_exe()?.canonicalize()?)?;
    Process::capture(std::process::id())?.descendant(root, host)?;
    let mut pipe = timed(UnixStream::connect(&path).context("connect to outer workspace broker")?)?;
    anyhow::ensure!(peer_pid(&pipe)? == host, "unexpected workspace broker PID");
    let mut reply = [0; 17];
    pipe.read_exact(&mut reply)
        .context("authenticate workspace broker")?;
    anyhow::ensure!(
        &reply[..16] == proof.as_bytes(),
        "invalid workspace broker proof"
    );
    let network = native::NETWORKS
        .into_iter()
        .find(|n| *n as u8 == reply[16])
        .context("unknown outer workspace network policy")?;
    Ok(Connection {
        pipe,
        path,
        network,
    })
}

/// 内层不能依赖外层允许 TCP 绑定或创建 Unix 监听器。由宿主提供已有的正向对照。
pub(in crate::sandbox) struct Fixture {
    pipe: UnixStream,
    pub port: u16,
    pub socket: PathBuf,
    pub network: ShellNetwork,
}

pub(in crate::sandbox) fn fixture() -> anyhow::Result<Fixture> {
    let Connection {
        mut pipe,
        path,
        network,
    } = connect()?;
    pipe.write_all(&[PROBE])?;
    let mut port = [0; 2];
    pipe.read_exact(&mut port)
        .context("obtain host loopback fixture")?;
    Ok(Fixture {
        pipe,
        port: u16::from_le_bytes(port),
        socket: path,
        network,
    })
}

impl Fixture {
    pub(in crate::sandbox) fn finish(mut self) -> anyhow::Result<()> {
        // 禁网探针不能把已关闭的监听器误认为被系统拦截。
        self.pipe.write_all(&[PROBE])?;
        native::failure::ready(&mut self.pipe, "host loopback fixture")?;
        Ok(())
    }
}

fn send(stream: &mut UnixStream, body: &[u8]) -> anyhow::Result<()> {
    anyhow::ensure!(body.len() <= MAX_REQUEST, "oversized workspace request");
    stream.write_all(&(body.len() as u32).to_le_bytes())?;
    stream.write_all(body)?;
    Ok(())
}

/// 内层启动器仍属于外层进程组的后代。交接后只等待退出状态；断开时由宿主负责回收。
pub(in crate::sandbox) fn proxy(
    mut request: Request,
    rules: Rules,
    mut control: UnixStream,
) -> anyhow::Result<i32> {
    request.env.remove(ENV);
    let prepare = || -> anyhow::Result<_> {
        let mut connection = connect()?;
        let body = serde_json::to_vec(&rules)?;
        connection.pipe.write_all(&[SPAWN])?;
        send(&mut connection.pipe, &body)?;
        native::failure::ready(&mut connection.pipe, "host Seatbelt launch")?;
        streams::send(&connection.pipe, &control).context("send nested standard streams")?;
        send(&mut connection.pipe, &serde_json::to_vec(&request)?)?;
        Ok(connection.pipe)
    };
    let mut pipe = match prepare() {
        Ok(pipe) => pipe,
        Err(error) => {
            native::failure::send(&mut control, &format!("nested workspace: {error:#}"))?;
            return Ok(125);
        }
    };

    drop(control);
    pipe.set_read_timeout(None)?;
    let mut status = [0; 4];
    pipe.read_exact(&mut status)
        .context("nested workspace exit status")?;
    super::exit_code(ExitStatus::from_raw(i32::from_le_bytes(status)))
}

/// stdin 是宿主交给新沙盒的连接。复制出的 fd 不继承；标准流在读取请求前就位。
pub(in crate::sandbox) fn receive(mut host: UnixStream) -> anyhow::Result<(Request, UnixStream)> {
    anyhow::ensure!(identity::sandboxed()?, "nested launcher missing Seatbelt");
    host.write_all(&[native::READY])?;
    let mut worker = [0];
    host.read_exact(&mut worker)?;
    drop(host);
    let mut pipe = timed(UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?))?;
    let control = streams::receive(&pipe)?;
    let prepare = (|| -> anyhow::Result<Request> {
        let mut request: Request = native::read_request(&mut pipe)?;
        anyhow::ensure!(
            request.delegated.is_none(),
            "only one workspace delegation is allowed"
        );
        anyhow::ensure!(
            request.worker as u8 == worker[0],
            "unexpected nested Worker mode"
        );
        anyhow::ensure!(request.program.is_absolute() && request.cwd.is_absolute());
        request.env.remove(ENV);
        if std::io::IsTerminal::is_terminal(&io::stdin()) {
            // 宿主已经建立独立会话；只有进入新策略后才将传来的从端设为控制终端。
            if unsafe { libc::ioctl(0, libc::TIOCSCTTY as _, 0) } < 0 {
                return Err(io::Error::last_os_error()).context("attach nested terminal");
            }
        }
        Ok(request)
    })();
    let mut control = control;
    let request = prepare.inspect_err(|error| {
        let _ = native::failure::send(
            &mut control,
            &format!("nested workspace handoff: {error:#}"),
        );
    })?;
    Ok((request, control))
}
