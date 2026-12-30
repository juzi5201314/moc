//! 用宿主 cwd 和 PATH 解析一次程序，然后绑定最终映像和方言。目标环境不能改变程序选择。
use super::{
    path::{dos, system_dir, windows_dir},
    unavailable,
};
use crate::{
    sandbox::{SandboxPolicy, SandboxScratch, WrappedCommand, native::Image},
    shell::{self, ShellChoice, ShellKind},
    tools::ToolError,
};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

pub(crate) fn system_cmd() -> io::Result<PathBuf> {
    Ok(system_dir()?.join("cmd.exe"))
}

pub(crate) fn resolve(configured: &str) -> Result<ShellChoice, ToolError> {
    let mut choice =
        shell::resolve_configured(configured).map_err(|e| unavailable(e.to_tool_message()))?;
    if shell::is_auto(configured) && choice.kind == ShellKind::Cmd {
        choice.program = system_cmd().map_err(unavailable)?;
    }
    bind(choice)
}

fn bind(mut choice: ShellChoice) -> Result<ShellChoice, ToolError> {
    use windows_sys::Win32::{
        Storage::FileSystem::GetBinaryTypeW,
        System::WindowsProgramming::{SCS_32BIT_BINARY, SCS_64BIT_BINARY},
    };
    let exe = |p: &Path| {
        p.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    };
    let raw = &choice.program;
    if !exe(raw)
        || (!raw.is_absolute()
            && (raw.has_root() || raw.parent().is_none_or(|p| p.as_os_str().is_empty())))
    {
        return Err(unavailable(
            "Select an unambiguous Windows shell executable (.exe)",
        ));
    }
    let path = raw.canonicalize().map_err(unavailable)?;
    if !exe(&path) || shell::kind_for(&path) != choice.kind || !path.is_file() {
        return Err(unavailable("shell image or dialect is ambiguous"));
    }
    super::path::validate(&path).map_err(unavailable)?;
    let mut kind = 0;
    // 不能仅凭文件扩展名把脚本或快捷方式认作程序。
    if unsafe { GetBinaryTypeW(super::path::wide(path.as_os_str()).as_ptr(), &mut kind) } == 0
        || !matches!(kind, SCS_32BIT_BINARY | SCS_64BIT_BINARY)
    {
        return Err(unavailable("invalid Windows shell executable"));
    }
    choice.program = path;
    Ok(choice)
}

#[derive(Debug)]
pub(crate) struct Bound {
    image: Image,
    choice: ShellChoice,
}
impl Bound {
    pub(crate) fn new(configured: &str) -> Result<Self, ToolError> {
        let choice = resolve(configured)?;
        let image = Image::open(&choice.program).map_err(unavailable)?;
        Ok(Self { choice, image })
    }
    pub(crate) fn check(&self, configured: &str) -> Result<ShellChoice, ToolError> {
        let current = resolve(configured)?;
        self.image.matches(&current.program).map_err(unavailable)?;
        if self.choice.kind != current.kind {
            return Err(ToolError::permission_changed());
        }
        Ok(self.choice.clone())
    }
}

pub(in crate::sandbox) fn wrap(
    shell: &ShellChoice,
    command: &str,
    _cwd: &Path,
    policy: &SandboxPolicy,
) -> Result<WrappedCommand, ToolError> {
    let shell = bind(shell.clone())?;
    if let Some(ticket) = &policy.launch_policy
        && ticket.bound_shell()?.program != shell.program
    {
        return Err(ToolError::permission_changed());
    }
    let scratch = policy.scratch()?;
    policy.prepare_paths()?;
    let (program, args) = shell::command_line(&shell, command);
    let mut envs = scratch.target_env(policy);
    if let Some(path) = shell.bash_tool_path() {
        envs.push(("PATH".into(), path));
    }
    let system = windows_dir().map_err(unavailable)?;
    envs.push(("SystemRoot".into(), system.clone().into()));
    envs.push(("WINDIR".into(), system.into()));
    envs.push(("COMSPEC".into(), system_cmd().map_err(unavailable)?.into()));
    // 子进程及其内层 moc 使用自己的本地状态目录，漫游配置仍由宿主提供。
    envs.push(("LOCALAPPDATA".into(), local_app_data(&scratch)?.into()));
    if policy.mode == moc_protocol::SessionPermission::WorkspaceOnly {
        let mut vars = BTreeMap::new();
        private_environment(&scratch, &mut vars)?;
        for (key, value) in vars {
            envs.push((key.into(), value.into()));
        }
    }
    Ok(WrappedCommand {
        program: program.into_os_string(),
        args,
        envs,
        scratch: Some(scratch),
        overlay_work: None,
    })
}

pub(in crate::sandbox) fn local_app_data(scratch: &SandboxScratch) -> Result<String, ToolError> {
    dos(&scratch.home.join("AppData/Local")).map_err(unavailable)
}
pub(in crate::sandbox) fn private_environment(
    scratch: &SandboxScratch,
    env: &mut BTreeMap<String, String>,
) -> Result<(), ToolError> {
    let home = dos(&scratch.home).map_err(unavailable)?;
    let system = windows_dir().map_err(unavailable)?;
    let root = dos(&system).map_err(unavailable)?;
    for key in ["SYSTEMROOT", "WINDIR"] {
        env.insert(key.into(), root.clone());
    }
    env.insert("USERPROFILE".into(), home.clone());
    env.insert("HOME".into(), home.clone());
    if let Some((drive, rest)) = home.split_once(':') {
        env.insert("HOMEDRIVE".into(), format!("{drive}:"));
        env.insert("HOMEPATH".into(), rest.into());
    }
    for (key, name) in [("LOCALAPPDATA", "Local"), ("APPDATA", "Roaming")] {
        let path = scratch.home.join("AppData").join(name);
        if !path.canonicalize().is_ok_and(|p| p == path) {
            return Err(ToolError::permission_changed());
        }
        env.insert(key.into(), dos(&path).map_err(unavailable)?);
    }
    Ok(())
}

/// CRT 只在双引号前和参数结尾对连续反斜杠作特殊处理。
fn quote(value: &str) -> String {
    let mut arg = String::from("\"");
    let mut slashes = 0;
    for c in value.chars() {
        if c == '\\' {
            slashes += 1;
            continue;
        }
        let count = if c == '"' { 2 * slashes + 1 } else { slashes };
        arg.extend(std::iter::repeat_n('\\', count));
        arg.push(c);
        slashes = 0;
    }
    arg.extend(std::iter::repeat_n('\\', 2 * slashes));
    arg.push('"');
    arg
}

pub(super) fn command_line(program: &Path, args: &[String], cmd: bool) -> io::Result<String> {
    let mut result = quote(&dos(program)?);
    if cmd {
        let [d, s, c, raw] = args else {
            return Err(io::Error::other("invalid cmd arguments"));
        };
        if d != "/D" || s != "/S" || c != "/C" {
            return Err(io::Error::other("invalid cmd switches"));
        }
        result.push_str(" /D /S /C ");
        result.push_str(raw);
    } else {
        for arg in args {
            result.push(' ');
            result.push_str(&quote(arg));
        }
    }
    if result.contains('\0') || result.encode_utf16().count() >= 32767 {
        return Err(io::Error::other("invalid command length or NUL byte"));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_shell_resolution_and_quoting() {
        let mut cmd = ShellChoice {
            kind: ShellKind::Cmd,
            program: "cmd.exe".into(),
        };
        assert!(bind(cmd.clone()).is_err());
        cmd.program = "test.cmd".into();
        assert!(bind(cmd.clone()).is_err());
        cmd.program = system_cmd().unwrap();
        let shell = bind(cmd).unwrap();
        let (_, args) = shell::command_line(&shell, r#"echo "hello world""#);
        let args: Vec<_> = args.into_iter().map(|s| s.into_string().unwrap()).collect();
        let line = command_line(&shell.program, &args, true).unwrap();
        assert!(line.ends_with(&args[3]));
        assert!(line.contains(" /D /S /C "));
        assert_eq!(quote(r#"one "two"\"#), r#""one \"two\"\\""#);
    }

    #[test]
    fn native_shell_binds_host_relative_path_and_rejects_replacement() {
        use std::fs;
        let root = tempfile::Builder::new()
            .prefix("moc shell ")
            .tempdir_in(".")
            .unwrap();
        let base = PathBuf::from(".").join(root.path().file_name().unwrap());
        let host = base.join("host");
        let bait = base.join("project");
        fs::create_dir(&host).unwrap();
        fs::create_dir(&bait).unwrap();
        let program = host.join("cmd.exe");
        fs::copy(system_cmd().unwrap(), &program).unwrap();
        fs::write(bait.join("cmd.exe"), "bait").unwrap();
        fs::write(host.join("other.cmd"), "exit 0").unwrap();
        let search = std::env::join_paths([&host, &bait]).unwrap();
        let resolved = bind(shell::resolve_explicit("cmd", Some(&search)).unwrap()).unwrap();
        assert_eq!(resolved.program, program.canonicalize().unwrap());
        assert!(bind(shell::resolve_explicit("other", Some(&search)).unwrap()).is_err());
        assert!(resolve(bait.join("cmd.exe").to_str().unwrap()).is_err());
        let text = program.to_str().unwrap();
        let bound = Bound::new(text).unwrap();
        assert_eq!(bound.check(text).unwrap().program, resolved.program);
        if fs::rename(&program, host.join("old.exe")).is_ok() {
            fs::copy(system_cmd().unwrap(), &program).unwrap();
            assert!(bound.check(text).is_err());
        } else {
            assert!(fs::write(&program, "changed").is_err());
        }
        assert!(!bait.join("executed").exists());
    }
}
