//! 会话级沙盒 scratch：临时目录、合成 HOME 与 HOME overlay 的 upper/work。
//!
//! 宿主临时目录可跨会话共享。合成 HOME、控制文件和私有运行目录单独放在用户状态目录内。

use std::path::PathBuf;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use std::{ffi::OsString, path::Path};

use tempfile::{Builder, TempDir};

#[derive(Debug)]
pub(crate) struct SandboxScratch {
    #[cfg(not(windows))]
    _root: TempDir,
    #[cfg(windows)]
    _root: super::windows::PrivateDir,
    pub tmp: PathBuf,
    pub var_tmp: PathBuf,
    pub home: PathBuf,
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    private: [super::Directory; 3],
    // overlay 两个字段只在 Linux（bwrap overlayfs）路径被读。
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub overlay_upper: PathBuf,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    overlay_work: PathBuf,
    /// 被拒绝路径的只读空文件占位；bwrap 用它遮蔽单个文件。
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub deny_file: PathBuf,
}

impl SandboxScratch {
    pub(crate) fn new() -> std::io::Result<Self> {
        #[cfg(unix)]
        let root = super::host::private_session()?;
        #[cfg(windows)]
        let root = super::windows::PrivateDir::new()?;
        #[cfg(not(any(unix, windows)))]
        let root = Builder::new().prefix("moc-sandbox-").tempdir()?;
        let tmp = root.path().join("tmp");
        let var_tmp = root.path().join("var-tmp");
        let home = root.path().join("home");
        let overlay_upper = root.path().join("overlay/upper");
        let overlay_work = root.path().join("overlay/work");
        let deny_file = root.path().join("deny-file");
        std::fs::File::create(&deny_file)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&deny_file, std::fs::Permissions::from_mode(0o444))?;
        }
        for directory in [
            &tmp,
            &var_tmp,
            &home,
            &tmp.join("cache"),
            &tmp.join("state"),
            &var_tmp.join("state"),
            &overlay_upper,
            &overlay_work,
        ] {
            std::fs::create_dir_all(directory)?;
        }
        // 只写 include 指令。原配置仍由受限的 Git 自己打开，不把宿主凭据拷进会话。
        std::fs::write(
            tmp.join("gitconfig"),
            git_layer(std::env::var_os("XDG_CONFIG_HOME").as_deref()),
        )?;
        #[cfg(windows)]
        for name in ["Local", "Roaming"] {
            std::fs::create_dir_all(home.join("AppData").join(name))?;
        }
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let private = {
            let bind = |path: &Path| {
                super::Directory::capture(path)
                    .ok_or_else(|| std::io::Error::other("cannot bind private workspace directory"))
            };
            [bind(&home)?, bind(&tmp)?, bind(&var_tmp)?]
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            // XDG 运行目录须为用户私有；包管理器等会在此创建锁和套接字。
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(tmp.join("runtime"))?;
        }
        Ok(Self {
            _root: root,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            private,
            tmp,
            var_tmp,
            home,
            overlay_upper,
            overlay_work,
            deny_file,
        })
    }

    /// 私有临时空间在 bwrap 中覆盖 /tmp，其他情况直接使用私有目录的真实路径。
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(super) fn private_tmp(&self, policy: &super::SandboxPolicy) -> &Path {
        if cfg!(target_os = "linux")
            && policy.mode != moc_protocol::SessionPermission::Landlock
            && policy.host.tmp.is_none()
        {
            Path::new("/tmp")
        } else {
            &self.tmp
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(super) fn target_env(&self, policy: &super::SandboxPolicy) -> Vec<(OsString, OsString)> {
        let private = self.private_tmp(policy);
        let tmp = policy
            .host
            .tmp
            .as_deref()
            .filter(|p| !policy.read_only && !policy.denied(p, super::Access::Write))
            .unwrap_or(private);
        let mut vars = vec![
            ("TMPDIR".into(), tmp.into()),
            ("TMP".into(), tmp.into()),
            ("TEMP".into(), tmp.into()),
        ];
        let state = match policy.mode {
            moc_protocol::SessionPermission::Landlock => private.join("state"),
            _ if cfg!(target_os = "linux") => PathBuf::from("/var/tmp/state"),
            _ => self.var_tmp.join("state"),
        };
        vars.push(("XDG_STATE_HOME".into(), state.into()));
        if policy.network == super::ShellNetwork::Loopback {
            // 本地代理可能转发到外网。避免命令默认继承宿主或登录凭据中的代理地址。
            for key in [
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "http_proxy",
                "https_proxy",
                "all_proxy",
            ] {
                vars.push((key.into(), OsString::new()));
            }
            for key in ["NO_PROXY", "no_proxy"] {
                vars.push((key.into(), "*".into()));
            }
        }
        if policy.mode != moc_protocol::SessionPermission::WorkspaceOnly
            && !policy.overlay_home
            && std::env::var_os("GIT_CONFIG_GLOBAL").is_none()
        {
            vars.push(("GIT_CONFIG_GLOBAL".into(), private.join("gitconfig").into()));
        }
        if policy.mode == moc_protocol::SessionPermission::WorkspaceOnly {
            vars.push(("HOME".into(), self.home.as_os_str().to_owned()));
        }
        policy.tool_env(private, &mut vars);
        vars
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(super) fn active(&self) -> bool {
        self.private.iter().all(super::Directory::active)
    }

    #[cfg(not(windows))]
    pub(crate) fn root(&self) -> &std::path::Path {
        self._root.path()
    }

    /// 为一次 bwrap 启动创建独立的 overlay workdir；overlayfs 要求它为空。
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn new_overlay_work(&self) -> std::io::Result<TempDir> {
        Builder::new()
            .prefix("work-")
            .tempdir_in(&self.overlay_work)
    }
}

fn git_layer(xdg: Option<&std::ffi::OsStr>) -> String {
    let xdg = xdg.map(PathBuf::from).filter(|p| p.is_absolute());
    let path = xdg
        .unwrap_or_else(|| PathBuf::from("~/.config"))
        .join("git/config");
    let mut config = String::from("[include]\n");
    if let Some(path) = path.to_str().filter(|s| !s.contains(char::is_control)) {
        let path = path.replace('\\', "\\\\").replace('"', "\\\"");
        config.push_str(&format!("\tpath = \"{path}\"\n"));
    }
    config.push_str("\tpath = ~/.gitconfig\n");
    config
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_all_scratch_directories() {
        let scratch = SandboxScratch::new().expect("创建 scratch");
        for path in [
            &scratch.tmp,
            &scratch.var_tmp,
            &scratch.home,
            &scratch.tmp.join("cache"),
            &scratch.overlay_upper,
        ] {
            assert!(path.is_dir(), "{} 应该是目录", path.display());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let runtime = scratch.tmp.join("runtime").metadata().expect("运行目录");
            assert!(runtime.is_dir());
            assert_eq!(runtime.permissions().mode() & 0o777, 0o700);
        }
        let work = scratch.new_overlay_work().expect("创建 workdir");
        assert!(work.path().is_dir());
        assert!(scratch.deny_file.is_file());
    }

    #[cfg(unix)]
    #[test]
    fn git_reads_host_config_but_global_writes_stay_in_session() {
        let home = tempfile::tempdir().unwrap();
        let original = home.path().join(".gitconfig");
        let contents = "[user]\n    name = Host\n";
        std::fs::write(&original, contents).unwrap();
        let scratch = SandboxScratch::new().unwrap();
        let layer = scratch.tmp.join("gitconfig");
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .env_clear()
                .env("HOME", home.path())
                .env("GIT_CONFIG_GLOBAL", &layer)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .current_dir(home.path())
                .arg("config")
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{:?}", output.stderr);
            output.stdout
        };
        assert_eq!(git(&["user.name"]), b"Host\n");
        git(&["--global", "user.name", "Session"]);
        assert_eq!(git(&["user.name"]), b"Session\n");
        assert_eq!(std::fs::read_to_string(&original).unwrap(), contents);
        assert!(!std::fs::read_to_string(&layer).unwrap().contains("Host"));
    }
}
