//! 用户确认后交接 Web 服务。保留原启动参数，覆盖实际端口；随机令牌仅经匿名管道传递。

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Command;

use anyhow::Context;
use moc_i18n::t;

pub const ENTRY: &str = "--resume-web-update";

pub struct Restart {
    pub(crate) exe: PathBuf,
    pub(crate) port: u16,
    pub(crate) generated_token: Option<String>,
    #[cfg(feature = "web")]
    pub(crate) staged: Option<crate::update::Staged>,
}

impl Restart {
    fn command(&self) -> std::io::Result<Command> {
        let mut command = Command::new(&self.exe);
        command.arg(ENTRY).args(std::env::args_os().skip(2));
        let (reader, mut writer) = std::io::pipe()?;
        writer.write_all(&self.port.to_be_bytes())?;
        if let Some(token) = &self.generated_token {
            writer.write_all(token.as_bytes())?;
        }
        command.stdin(reader);
        Ok(command)
    }

    /// 在运行时、监听器和 WebSocket 全部释放以后才进入新程序。
    pub fn launch(self) -> anyhow::Result<()> {
        #[cfg(feature = "web")]
        if let Some(staged) = &self.staged
            && let Err(error) = staged.apply(&self.exe)
        {
            eprintln!("更新尚未应用：{error}");
        }
        self.replace()
            .context(t!("cli.update.restart_failed").to_string())
    }

    #[cfg(unix)]
    fn replace(self) -> std::io::Result<()> {
        use std::os::unix::process::CommandExt;
        Err(self.command()?.exec())
    }

    #[cfg(windows)]
    fn replace(self) -> std::io::Result<()> {
        // Windows 没有 exec；首个进程保留前台控制台位置。后续重启用约定退出码
        // 交给同一个父进程拉起，不积累一串等待中的旧进程。
        const RESTART: i32 = 0x4d4f43;
        if std::env::args_os().nth(1).is_some_and(|arg| arg == ENTRY) {
            std::process::exit(RESTART);
        }
        loop {
            let code = self.command()?.status()?.code().unwrap_or(1);
            if code != RESTART {
                std::process::exit(code);
            }
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn replace(self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

/// 显式指定的令牌留在原参数中；默认启动和无值 `--token` 都从管道接收随机令牌。
pub fn restore(args: &mut crate::CliArgs, mut input: impl Read) -> anyhow::Result<()> {
    let mut port = [0; 2];
    input.read_exact(&mut port)?;
    let port = u16::from_be_bytes(port);
    anyhow::ensure!(port != 0, "{}", t!("cli.update.restart_failed"));
    args.port = Some(port);
    args.no_open = true;
    if args.token.as_ref().is_none_or(Option::is_none) {
        let mut bytes = vec![0; 32];
        input.read_exact(&mut bytes)?;
        anyhow::ensure!(
            bytes.iter().all(u8::is_ascii_hexdigit),
            "{}",
            t!("cli.update.restart_failed")
        );
        args.token = Some(Some(String::from_utf8(bytes)?));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn restart_preserves_actual_port_and_token_without_reopening_the_browser() {
        for token in [None, Some(None), Some(Some("user-supplied".to_string()))] {
            let mut args = crate::CliArgs::parse_from(["moc", "--port", "0"]);
            args.token = token.clone();
            let mut handoff = 38001u16.to_be_bytes().to_vec();
            let expected = if token.as_ref().is_none_or(Option::is_none) {
                assert!(restore(&mut args, &handoff[..]).is_err());
                let generated = "a".repeat(32);
                handoff.extend(generated.as_bytes());
                Some(Some(generated))
            } else {
                token
            };
            restore(&mut args, &handoff[..]).unwrap();
            assert_eq!(args.port, Some(38001));
            assert_eq!(args.token, expected);
            assert!(args.no_open);
        }
    }
}
