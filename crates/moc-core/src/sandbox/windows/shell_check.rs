//! 工作区权限和交互诊断共用的 Shell 自检。只运行固定命令，不接触真实工作区。
use super::{container, network, path, policy, shell};
use crate::{
    config::ResolvedConfig,
    sandbox::{SandboxPolicy, SandboxScratch, SandboxSupport, ShellNetwork, native::Image},
    shell::{ShellChoice, ShellKind},
};
use moc_protocol::{
    SessionPermission as Mode, ShellCheckParams, ShellCheckStatus as Status, ShellReport,
};
use mxc_sdk::v1::{self, WaitResult};
use parking_lot::Mutex;
use std::{
    collections::BTreeMap,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::Arc,
};

fn runtime_dll(choice: &ShellChoice) -> Option<PathBuf> {
    let bin = choice.program.parent()?;
    let bin = if choice.kind == ShellKind::GitBash {
        bin.parent()?.join("usr/bin")
    } else {
        bin.to_owned()
    };
    ["msys-2.0.dll", "cygwin1.dll"]
        .into_iter()
        .find_map(|name| bin.join(name).canonicalize().ok())
}

// 只读 PE 版本资源，不为获取版本号执行宿主上的 git 或加载 DLL。
fn version(file: &Path) -> Option<String> {
    use std::ptr;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
    };
    let file = path::wide(file.as_os_str());
    unsafe {
        let size = GetFileVersionInfoSizeW(file.as_ptr(), ptr::null_mut());
        if size == 0 || size > 1024 * 1024 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let mut data = ptr::null_mut();
        let mut len = 0;
        if GetFileVersionInfoW(file.as_ptr(), 0, size, buf.as_mut_ptr().cast()) == 0
            || VerQueryValueW(buf.as_ptr().cast(), [92, 0].as_ptr(), &mut data, &mut len) == 0
            || len < size_of::<VS_FIXEDFILEINFO>() as u32
        {
            return None;
        }
        let info = data.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        let hi = info.dwFileVersionMS;
        Some(format!(
            "{}.{}.{}",
            hi >> 16,
            hi & 65535,
            info.dwFileVersionLS >> 16
        ))
    }
}

use crate::sandbox::shell_probe::{classify, script};

// 诊断只保留开头，仍须读到 EOF，以免错误输出塞满管道阻塞启动器。
fn read_diagnostic(mut stderr: impl std::io::Read) -> std::io::Result<Vec<u8>> {
    use std::io::{self, Read};
    let mut bytes = Vec::new();
    stderr.by_ref().take(64 * 1024).read_to_end(&mut bytes)?;
    io::copy(&mut stderr, &mut io::sink())?;
    Ok(bytes)
}

fn probe(choice: &ShellChoice, mode: Mode, msys: bool) -> anyhow::Result<(Status, Option<String>)> {
    let scratch = Arc::new(SandboxScratch::new()?);
    let mut sandbox = SandboxPolicy::full(scratch.tmp.clone());
    sandbox.mode = mode;
    sandbox.network = ShellNetwork::Off;
    sandbox.scratch = Some(scratch.clone());
    let program = &choice.program;
    let (_, args) = crate::shell::command_line(choice, script(choice.kind));
    let args = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let mut request = container(shell::command_line(
        program,
        &args,
        choice.kind == ShellKind::Cmd,
    )?);
    request.working_directory = Some(path::dos(&scratch.tmp)?);
    let mut env = BTreeMap::new();
    shell::private_environment(&scratch, &mut env)?;
    for key in ["TEMP", "TMP"] {
        env.insert(key.into(), path::dos(&scratch.tmp)?);
    }
    env.insert("PATH".into(), path::dos(&path::system_dir()?)?);
    if super::broker::requested() {
        use crate::{sandbox::native::Launch, tools::bash::ProcessGroup};
        use std::{
            os::windows::io::AsRawHandle,
            process::Stdio,
            time::{Duration, Instant},
        };
        let (mut cmd, mut launch) =
            Launch::build(&sandbox, program, args, env, &scratch.tmp, false, None)?;
        let group = ProcessGroup::new_windows(None)?;
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Err(error) = group.assign_running_process(child.as_raw_handle()) {
            let _ = child.kill();
            return Err(error.into());
        }
        let stderr = child.stderr.take().expect("已配置 stderr 管道");
        let stdout = child.stdout.take().expect("已配置 stdout 管道");
        let output = std::thread::Builder::new().spawn(move || read_diagnostic(stdout))?;
        let diagnostic = std::thread::Builder::new().spawn(move || read_diagnostic(stderr))?;
        launch.confirm(&sandbox, &Default::default(), Some(child.id()))?;
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait()?
                && output.is_finished()
                && diagnostic.is_finished()
            {
                let stdout = output
                    .join()
                    .map_err(|_| anyhow::anyhow!("读取 Shell 自检输出失败"))??;
                let stderr = diagnostic
                    .join()
                    .map_err(|_| anyhow::anyhow!("读取 Shell 自检输出失败"))??;
                return Ok(classify(
                    msys,
                    status.code().unwrap_or(-1),
                    &stdout,
                    &stderr,
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        return Ok((Status::Failed, Some("timeout (4 s)".into())));
    }
    let rules = policy::compile(&sandbox, program, program, false)?;
    request.environment = Some(env.into_iter().collect());
    request.network = Some(network(ShellNetwork::Off));
    request.filesystem = Some(rules.filesystem(false)?);
    request.timeout_ms = Some(4000);
    let result = v1::run(request, Default::default())?;
    Ok(match result.outcome {
        WaitResult::Exited(code) => classify(msys, code, &result.stdout, &result.stderr),
        WaitResult::TimedOut => (Status::Failed, Some("timeout (4 s)".into())),
    })
}

fn fingerprint(choice: &ShellChoice, runtime: Option<&Path>) -> std::io::Result<u64> {
    let mut hash = DefaultHasher::new();
    // 探针、后端构建、系统更新和嵌套执行环境任一变化均使旧结果失效。
    script(choice.kind).hash(&mut hash);
    super::broker::requested().hash(&mut hash);
    for file in [
        std::env::current_exe()?,
        path::system_dir()?.join("ntdll.dll"),
    ] {
        let meta = fs::metadata(file)?;
        meta.len().hash(&mut hash);
        meta.modified()?.hash(&mut hash);
    }
    for file in std::iter::once(choice.program.as_path()).chain(runtime) {
        let f = fs::File::open(file)?;
        file.hash(&mut hash);
        path::file_id(&f)?.hash(&mut hash);
        f.metadata()?.modified()?.hash(&mut hash);
    }
    Ok(hash.finish())
}

fn claim(home: &Path, key: u64) -> bool {
    let dir = home.join("shell-notices");
    fs::create_dir_all(&dir).is_ok()
        && fs::File::create_new(dir.join(format!("{key:016x}"))).is_ok()
}

pub(crate) fn check(
    config: &ResolvedConfig,
    support: &SandboxSupport,
    params: ShellCheckParams,
) -> Option<ShellReport> {
    let cwd = params.cwd.as_deref().map(Path::new).unwrap_or(&config.cwd);
    let (sandbox, policy, _) = config.preview_policy(cwd).ok()?;
    let mode = params.mode.unwrap_or(sandbox.default_mode);
    let selected = if mode.is_unsandboxed() {
        Mode::Workspace
    } else {
        mode
    };
    let mut report = None;
    for candidate in [
        selected,
        if selected == Mode::Workspace {
            Mode::WorkspaceOnly
        } else {
            Mode::Workspace
        },
    ] {
        let Some((key, mut item)) = inspect(
            policy.trusted_shell()?,
            support,
            candidate,
            &config.home,
            params.refresh,
        ) else {
            continue;
        };
        if item.status != Status::Ready {
            item.show_prompt = params.notify
                && item.status != Status::Failed
                && std::env::var_os("CI").is_none()
                && claim(&config.home, key);
            if !params.refresh {
                return Some(item);
            }
        }
        if report
            .as_ref()
            .is_none_or(|r: &ShellReport| r.status == Status::Ready)
        {
            report = Some(item);
        }
    }
    report
}

/// 权限检查不领取交互提醒，也不依赖前端是否已调用过自检。
pub(crate) fn workspace_status(
    support: &SandboxSupport,
    trusted: &str,
    mode: Mode,
    home: &Path,
) -> Option<Status> {
    inspect(trusted, support, mode, home, false).map(|(_, report)| report.status)
}

fn inspect(
    configured: &str,
    support: &SandboxSupport,
    mode: Mode,
    home: &Path,
    refresh: bool,
) -> Option<(u64, ShellReport)> {
    if mode.is_unsandboxed() || !support.offline_modes.contains(&mode) {
        return None;
    }
    let failed = |detail: String| {
        Some((
            0,
            ShellReport {
                shell: "Shell".into(),
                path: configured.into(),
                runtime_version: None,
                status: Status::Failed,
                detail: Some(detail),
                show_prompt: false,
            },
        ))
    };
    let choice = match shell::resolve(configured) {
        Ok(choice) => choice,
        Err(error) => return failed(error.to_string()),
    };
    let runtime = runtime_dll(&choice);
    let msys = runtime
        .as_deref()
        .and_then(Path::file_name)
        .is_some_and(|name| name.eq_ignore_ascii_case("msys-2.0.dll"));
    let key = match fingerprint(&choice, runtime.as_deref()) {
        Ok(key) => key,
        Err(error) => return failed(format!("Shell fingerprint: {error}")),
    };
    // 普通和严格工作区各保留最近一次结果。超时和未知错误仅短暂合并并发请求。
    type Entry = (u64, std::time::Instant, ShellReport);
    static LAST: [Mutex<Option<Entry>>; 2] = [const { Mutex::new(None) }; 2];
    let mut last = LAST[usize::from(mode == Mode::WorkspaceOnly)].lock();
    let cache = home
        .join("shell-check")
        .join(format!("{}.json", mode.as_str()));
    if !refresh {
        if let Some((id, at, report)) = &*last
            && *id == key
            && (report.status != Status::Failed || at.elapsed().as_secs() < 10)
        {
            return Some((key, report.clone()));
        }
        if let Ok(bytes) = fs::read(&cache)
            && let Ok((id, report)) = serde_json::from_slice::<(u64, ShellReport)>(&bytes)
            && id == key
            && report.status != Status::Failed
            && !report.show_prompt
        {
            *last = Some((id, std::time::Instant::now(), report.clone()));
            return Some((id, report));
        }
    }
    {
        let _image = match Image::open(&choice.program) {
            Ok(image) => image,
            Err(error) => return failed(format!("Shell image: {error}")),
        };
        let (status, detail) = probe(&choice, mode, msys).unwrap_or_else(|error| {
            let reason = match error.downcast_ref::<v1::Error>() {
                Some(error) => super::sdk_error(error),
                None => format!("{error:#}"),
            };
            (Status::Failed, Some(reason))
        });
        let report = ShellReport {
            shell: choice.display_name(),
            path: match path::dos(&choice.program) {
                Ok(path) => path,
                Err(error) => return failed(format!("Shell path: {error}")),
            },
            runtime_version: runtime.as_deref().filter(|_| msys).and_then(version),
            status,
            detail,
            show_prompt: false,
        };
        if status == Status::Failed {
            let _ = fs::remove_file(cache);
        } else if let Ok(text) = serde_json::to_string(&(key, &report))
            && fs::create_dir_all(home.join("shell-check")).is_ok()
        {
            let _ = crate::config::editor::write_atomic(&cache, &text);
        }
        *last = Some((key, std::time::Instant::now(), report.clone()));
        Some((key, report))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 可用不同安装的 Git Bash 或独立 MSYS2 做受限启动对照。
    #[test]
    fn native_shell_check_selected_runtime() {
        let Ok(program) = std::env::var("MOC_GIT_BASH_PATH") else {
            return;
        };
        let Ok(expected) = std::env::var("MOC_TEST_MSYS_STATUS") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let config = ResolvedConfig::load(&crate::CoreConfig {
            cwd: dir.path().to_owned(),
            home: dir.path().join("state"),
            user_home: Some(dir.path().to_owned()),
            ..Default::default()
        })
        .unwrap();
        let mut support = SandboxSupport::full_only();
        support.offline_modes.push(Mode::Workspace);
        let run = |mode, notify| {
            check(
                &config,
                &support,
                ShellCheckParams {
                    cwd: None,
                    mode: Some(mode),
                    notify,
                    refresh: false,
                },
            )
        };
        assert!(!run(Mode::Full, false).unwrap().show_prompt);
        let configured = config.policy.trusted_shell().unwrap();
        let status = workspace_status(&support, configured, Mode::Workspace, &config.home);
        let result = run(Mode::Workspace, false).unwrap();
        assert_eq!(format!("{:?}", result.status), expected, "{result:?}");
        assert_eq!(status, Some(result.status));
        assert_eq!(run(Mode::Full, false).unwrap(), result);
        assert!(result.runtime_version.is_some());
        assert!(!result.show_prompt);
        let prompt = run(Mode::Workspace, true).unwrap();
        assert_eq!(
            prompt.show_prompt,
            result.status == Status::IncompatibleMsys && std::env::var_os("CI").is_none()
        );
        assert_eq!(run(Mode::Workspace, true).unwrap(), result);
        assert_eq!(
            Path::new(&result.path).canonicalize().unwrap(),
            Path::new(&program).canonicalize().unwrap()
        );
    }
    #[test]
    fn native_shell_warning_needs_msys_namespace_denial() {
        let stderr = br"fatal error - NtCreateDirectoryObject(\BaseNamedObjects\msys-2.0S5-1234): 0xC0000022";
        let code = 0xc0000142u32 as i32;
        let mut noisy = stderr.to_vec();
        noisy.resize(128 * 1024, b' ');
        let mut input = noisy.as_slice();
        let diagnostic = read_diagnostic(&mut input).unwrap();
        assert!(input.is_empty() && diagnostic.len() < noisy.len());
        assert_eq!(
            classify(true, code, b"", &diagnostic).0,
            Status::IncompatibleMsys
        );
        assert_eq!(
            classify(true, code, b"", stderr).0,
            Status::IncompatibleMsys
        );
        assert_eq!(classify(false, code, b"", stderr).0, Status::Failed);
        assert_eq!(classify(true, 0, b"MOC_SHELL_OK", stderr).0, Status::Ready);
        let home = tempfile::tempdir().unwrap();
        assert!(claim(home.path(), 1));
        assert!(!claim(home.path(), 1));
        assert!(claim(home.path(), 2));
    }
}
