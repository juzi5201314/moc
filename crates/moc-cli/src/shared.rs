//! 按需启动的独立 Core。控制连接登记进程，业务连接只能兑换一次性票据。
use moc_shared::ipc as platform;
mod client;
mod host;
use anyhow::{Context, ensure};
pub(crate) use client::Client;
use moc_core::{CoreConfig, PtcWorkerCommand};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const ENTRY: &str = "--moc-shared-core";
pub mod image;
const TIMEOUT: Duration = Duration::from_secs(15);
const MAX: usize = 16 * 1024 * 1024;

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone)]
struct Identity {
    home: PathBuf,
    overlays: Vec<PathBuf>,
    session_dir: Option<PathBuf>,
    user: Option<PathBuf>,
    build: String,
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

impl Identity {
    fn new(config: &CoreConfig) -> Self {
        Self {
            home: canonical(&config.home),
            overlays: config.overlays.iter().map(|p| canonical(p)).collect(),
            session_dir: config.session_dir.as_deref().map(canonical),
            user: config.user_home.clone(),
            build: format!(
                "{}:2:{}:{}:{}",
                crate::VERSION,
                cfg!(feature = "web"),
                cfg!(feature = "tui"),
                cfg!(feature = "acp")
            ),
        }
    }

    fn endpoint(&self) -> anyhow::Result<PathBuf> {
        // 版本仅用于握手；不让升级后的进程悄悄创建第二个同身份实例。
        let data =
            serde_json::to_vec(&(&self.home, &self.overlays, &self.session_dir, &self.user))?;
        let key = format!("{:x}", Sha256::digest(data));
        Ok(platform::directory()?.join(format!("{}.sock", &key[..40])))
    }

    fn spawn(&self) -> anyhow::Result<()> {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg(ENTRY)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for name in [
            "HOME",
            "USERPROFILE",
            "SystemRoot",
            "WINDIR",
            "LOCALAPPDATA",
            "APPDATA",
            "PROGRAMDATA",
            "TEMP",
            "TMP",
            "LANG",
            "LC_ALL",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        #[cfg(unix)]
        command
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .current_dir("/");
        command.env("MOC_HOME", &self.home);
        platform::detach(&mut command);
        let mut child = command.spawn()?;
        let pipe = child.stdin.take().expect("已配置管道");
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        serde_json::to_writer(pipe, self)?;
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
enum Hello {
    Register(Identity),
    Stream { instance: String, ticket: String },
}

#[derive(Serialize, Deserialize)]
struct Registration {
    instance: String,
    cwd: PathBuf,
    vars: Vec<(Vec<u8>, Vec<u8>)>,
    #[cfg(feature = "web")]
    web: Option<moc_web::WebOptions>,
}

#[cfg(unix)]
fn encode(s: OsString) -> Vec<u8> {
    use std::os::unix::ffi::OsStringExt;
    s.into_vec()
}
#[cfg(unix)]
fn decode(s: Vec<u8>) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(s)
}
#[cfg(windows)]
fn encode(s: OsString) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().flat_map(u16::to_le_bytes).collect()
}
#[cfg(windows)]
fn decode(s: Vec<u8>) -> OsString {
    use std::os::windows::ffi::OsStringExt;
    OsString::from_wide(
        &s.chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect::<Vec<_>>(),
    )
}

#[derive(Serialize, Deserialize)]
struct Ready {
    support: moc_shared::sandbox::SandboxSupport,
    browser: moc_protocol::methods::BrowserProbeResult,
    language: String,
}

#[derive(Serialize, Deserialize, Clone, Copy)]
enum Open {
    Rpc,
    Personal,
    #[cfg(feature = "web")]
    Http(std::net::SocketAddr),
    #[cfg(feature = "web")]
    Restart,
    #[cfg(feature = "web")]
    Listen,
}

async fn send(stream: &mut (impl AsyncWrite + Unpin), data: &impl Serialize) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(data)?;
    ensure!(bytes.len() <= MAX, "本机登记帧过大");
    stream.write_u32(bytes.len() as u32).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await?;
    Ok(())
}
async fn recv<T: DeserializeOwned>(stream: &mut (impl AsyncRead + Unpin)) -> anyhow::Result<T> {
    let len = stream.read_u32().await? as usize;
    ensure!(len <= MAX, "本机登记帧过大");
    let mut buf = vec![0; len];
    stream.read_exact(&mut buf).await?;
    serde_json::from_slice(&buf).context("无效的本机登记帧")
}

/// 个人页是登记后另开的私有流，不暴露在可由其他前端调用的业务 RPC 中。
async fn personal_stream(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    mut outgoing: tokio::sync::mpsc::Receiver<serde_json::Value>,
    incoming: tokio::sync::mpsc::Sender<serde_json::Value>,
) -> anyhow::Result<()> {
    let (mut read, mut write) = tokio::io::split(stream);
    tokio::select! {
        result=async {
            while let Some(value)=outgoing.recv().await {send(&mut write,&value).await?;}
            Ok(())
        }=>result,
        result=async {
            loop {let value=recv(&mut read).await?;if incoming.send(value).await.is_err(){return Ok(())}}
        }=>result,
    }
}

#[cfg(test)]
#[tokio::test]
async fn personal_stream_closes_with_the_owning_terminal() {
    use serde_json::json;
    use tokio::sync::mpsc::channel;

    let (local, host) = tokio::io::duplex(32);
    let (commands, input) = channel(1);
    let (output, mut replies) = channel(1);
    let (reply, incoming) = channel(1);
    let (request, mut received) = channel(1);
    let client = tokio::spawn(personal_stream(local, input, output));
    let server = tokio::spawn(personal_stream(host, incoming, request));
    tokio::time::timeout(TIMEOUT, async {
        for command in [
            json!({"type":"list"}),
            json!({"type":"grant","write":false}),
        ] {
            commands.send(command.clone()).await.unwrap();
            assert_eq!(received.recv().await.unwrap(), command);
        }
        let screenshot = json!({"type":"capture","image":"a".repeat(4096)});
        reply.send(screenshot.clone()).await.unwrap();
        assert_eq!(replies.recv().await.unwrap(), screenshot);
        drop(commands);
        assert!(received.recv().await.is_none());
        client.await.unwrap().unwrap();
        assert!(server.await.unwrap().is_err());
    })
    .await
    .unwrap();
}

/// 启动入口只读取非敏感配置路径。完整环境在锁竞争结束、端点验证通过后经私有流登记。
pub async fn serve() -> anyhow::Result<()> {
    let identity: Identity = serde_json::from_reader(std::io::stdin().lock())?;
    let endpoint = identity.endpoint()?;
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(endpoint.with_extension("lock"))?;
    if let Err(error) = lock.try_lock() {
        return match error {
            std::fs::TryLockError::WouldBlock => Ok(()),
            std::fs::TryLockError::Error(e) => Err(e.into()),
        };
    }
    let config = CoreConfig {
        home: identity.home.clone(),
        cwd: identity.home.clone(),
        user_home: identity.user.clone(),
        session_dir: identity.session_dir.clone(),
        overlays: identity.overlays.clone(),
        ptc_worker: Some(PtcWorkerCommand::builtin(std::env::current_exe()?)),
        ..Default::default()
    };
    let listener = platform::listen(&endpoint)?;
    let result = host::serve(identity, listener, config).await;
    #[cfg(unix)]
    let _ = std::fs::remove_file(&endpoint);
    drop(lock);
    result
}
