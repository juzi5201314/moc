//! 原生 Windows 工作区。启动器先进入 moc 的 Job，再创建受限进程并转交标准流。
use super::{
    SandboxRunner,
    native::{Request, unavailable},
};
use crate::tools::ToolError;
use mxc_sdk::v1::{
    self, ContainerRequest, Containment, MxcProcess, NetworkAction, NetworkEgressPolicy,
    NetworkIngressPolicy, NetworkPolicy, SpawnExtendedOptions, SpawnStdio, WaitResult,
};
use std::{io, path::Path, process::Command};

pub(super) mod boundary;
pub(super) mod broker;
mod channel;
mod path;
mod policy;
mod private;
mod shell;
pub(crate) mod shell_check;
mod volumes;

pub(super) use channel::{Channel, accept, verify_peer};
pub(super) use path::{file_id, fixed};
pub(crate) use path::{identity, landing};
pub(super) use policy::{Plan, Rules, permits, runtime_read, validate};
pub(super) use private::{PrivateDir, create_dir};
pub(crate) use shell::{Bound, resolve, system_cmd};
pub(super) use shell::{local_app_data, private_environment, wrap};

pub(super) const ABSENT: &str = "Windows ProcessContainer API not present";
pub(super) fn available() -> Result<Option<SandboxRunner>, String> {
    if broker::requested() {
        // 委托端点和卷边界由 verify_windows 一并验证。
        return Ok(Some(SandboxRunner::ProcessContainer));
    }
    let support = v1::platform_support();
    let reports = support
        .available_methods
        .iter()
        .any(|method| method == "processcontainer");
    let probe = v1::probe(None).map_err(|error| sdk_error(&error))?;
    if !reports && !probe.probes.base_container_api_present {
        return Ok(None);
    }
    check_probe(&probe)?;
    if !reports {
        return Err("ProcessContainer not listed as an available isolation method".into());
    }
    Ok(Some(SandboxRunner::ProcessContainer))
}

/// SDK 消息和 details 可能包含请求内容。只返回无参数的操作名及错误码。
pub(super) fn sdk_error(error: &v1::Error) -> String {
    let operation = error.operation.as_deref().unwrap_or("ProcessContainer");
    match error.native_code.as_deref() {
        Some(code) => format!("{operation} {code} ({:?})", error.code),
        None => format!("{operation}: {:?}", error.code),
    }
}

fn check_probe(probe: &v1::ProbeOutput) -> Result<(), String> {
    if let Some(reason) = &probe.error {
        return Err(format!("ProcessContainer: {reason}"));
    }
    if !probe.probes.base_container_supports_deny_paths {
        return Err("ProcessContainer lacks deny-path support".into());
    }
    if probe.tier.is_none() {
        return Err("no compatible ProcessContainer isolation tier".into());
    }
    Ok(())
}

pub(super) fn command(entry: &Path, plan: &Plan) -> Result<Command, ToolError> {
    let mut command = Command::new(entry);
    let system = path::windows_dir().map_err(unavailable)?;
    let local =
        std::env::var_os("LOCALAPPDATA").ok_or_else(|| unavailable("LOCALAPPDATA unavailable"))?;
    command
        .env_clear()
        .current_dir(&system)
        .env("SystemRoot", &system)
        .env("WINDIR", &system)
        .env("LOCALAPPDATA", local)
        .env("PATH", path::system_dir().map_err(unavailable)?);
    if matches!(plan, Plan::Nested { .. }) {
        command.env(
            broker::ENV,
            std::env::var_os(broker::ENV).ok_or_else(|| unavailable("missing workspace broker"))?,
        );
    }
    Ok(command)
}

pub(crate) fn terminal(command: &Command) -> portable_pty::CommandBuilder {
    let mut builder = portable_pty::CommandBuilder::new(command.get_program());
    builder.env_clear();
    for (key, value) in command.get_envs() {
        if let Some(value) = value {
            builder.env(key, value);
        }
    }
    if let Some(path) = command.get_current_dir() {
        builder.cwd(path);
    }
    for arg in command.get_args() {
        builder.arg(arg);
    }
    builder
}

/// portable-pty 的 ConPTY 继承光标位置，收到 DSR 回复之前不会运行子进程。
pub(crate) fn initialize_terminal(input: &mut dyn io::Write) -> io::Result<()> {
    input.write_all(b"\x1b[1;1R")?;
    input.flush()
}
fn network(mode: super::ShellNetwork) -> NetworkPolicy {
    let action = if mode.external() {
        NetworkAction::Allow
    } else {
        NetworkAction::Deny
    };
    NetworkPolicy {
        egress: Some(NetworkEgressPolicy {
            default: Some(action),
            ..Default::default()
        }),
        ingress: Some(NetworkIngressPolicy {
            default: Some(action),
            // MXC 单独控制双向宿主回环，外部出入站仍使用上面的默认拒绝。
            host_loopback: Some(if mode == super::ShellNetwork::Off {
                NetworkAction::Deny
            } else {
                NetworkAction::Allow
            }),
        }),
        ..Default::default()
    }
}

/// moc 和 PowerShell 在进入 main 前就会初始化 USER32。允许 Win32k 调用，仍隔离
/// 容器外的桌面对象，并禁止剪贴板、输入注入、桌面切换及系统设置变更。
fn container(command: String) -> ContainerRequest {
    let mut request = ContainerRequest::new(command);
    request.containment = Containment::ProcessContainer(Default::default());
    request.ui = Some(v1::UiPolicy {
        disable: false,
        ..Default::default()
    });
    request.inherit_default_environment = Some(false);
    request
}

pub(super) struct Target {
    request: ContainerRequest,
    host: Option<broker::Host>,
}

pub(super) fn prepare_target(mut request: Request) -> anyhow::Result<Target> {
    let Plan::Local { rules, delegate } = request.rules else {
        anyhow::bail!("missing host validation")
    };
    request
        .env
        .retain(|k, _| !k.eq_ignore_ascii_case(broker::ENV));
    anyhow::ensure!(
        request
            .env
            .iter()
            .all(|(k, v)| !k.is_empty() && !k.contains(['=', '\0']) && !v.contains('\0'))
    );
    let mut host = None;
    if delegate
        && !request.worker
        && let Ok((server, name)) = broker::Host::bind(rules.clone())
    {
        request.env.insert(broker::ENV.into(), name);
        host = Some(server);
    }
    let mut target = container(shell::command_line(
        &request.program,
        &request.args,
        request.cmd,
    )?);
    target.working_directory = Some(path::dos(&request.cwd)?);
    target.environment = Some(request.env.into_iter().collect());
    target.network = Some(network(if request.worker {
        super::ShellNetwork::Off
    } else {
        rules.network
    }));
    target.filesystem = Some(rules.filesystem(request.worker)?);
    let probe = v1::probe(Some(&target)).map_err(|e| anyhow::anyhow!(sdk_error(&e)))?;
    check_probe(&probe).map_err(anyhow::Error::msg)?;
    anyhow::ensure!(
        probe.needs_dacl_augmentation != Some(true),
        "ProcessContainer requires DACL augmentation"
    );
    Ok(Target {
        request: target,
        host,
    })
}

pub(super) fn spawn(target: Target) -> Result<MxcProcess, v1::Error> {
    let mut options = SpawnExtendedOptions::default();
    options.stdio = SpawnStdio::Inherit;
    let process = v1::spawn_with_extended_options(target.request, options)?;
    if let Some(host) = target.host {
        host.start(process.id());
    }
    Ok(process)
}

pub(super) fn wait(mut child: MxcProcess) -> anyhow::Result<i32> {
    Ok(match child.wait()? {
        WaitResult::Exited(code) => code,
        WaitResult::TimedOut => 124,
    })
}
