//! 每次请求各有一个宿主转发进程。断开连接或内层启动器退出时由父作业统一回收。
use super::*;
use mxc_sdk::v1::{self, WaitResult};
use portable_pty::{PtySize, native_pty_system};
use std::{io::IsTerminal, os::windows::io::AsHandle, sync::Mutex};
use windows_sys::Win32::System::Console::*;

const INPUT: u8 = 1;
const OUTPUT: u8 = 2;
const ERROR: u8 = 3;
const EXIT: u8 = 4;
const RESIZE: u8 = 5;
const BLOCK: usize = 8192;

type Sender = Arc<Mutex<Stream>>;
fn send(sender: &Sender, kind: u8, bytes: &[u8]) -> io::Result<()> {
    let mut pipe = sender.lock().unwrap();
    pipe.renew();
    pipe.write_all(&[kind])?;
    pipe.write_all(&(bytes.len() as u16).to_le_bytes())?;
    pipe.write_all(bytes)
}
fn receive(pipe: &mut Stream, buf: &mut [u8; BLOCK]) -> anyhow::Result<(u8, usize)> {
    while pipe.available()? == 0 {
        thread::sleep(Duration::from_millis(4));
    }
    pipe.renew();
    let mut head = [0; 3];
    pipe.read_exact(&mut head)?;
    let len = u16::from_le_bytes([head[1], head[2]]) as usize;
    anyhow::ensure!(len <= BLOCK);
    pipe.read_exact(&mut buf[..len])?;
    Ok((head[0], len))
}
fn pump(
    mut reader: impl Read + Send + 'static,
    sender: Sender,
    kind: u8,
) -> thread::JoinHandle<io::Result<()>> {
    thread::spawn(move || {
        let mut buf = [0; BLOCK];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                if kind == INPUT {
                    send(&sender, kind, &[])?;
                }
                return Ok(());
            }
            send(&sender, kind, &buf[..n])?;
        }
    })
}

fn dimensions() -> [u8; 4] {
    let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
    if unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut info) } == 0 {
        return [0; 4];
    }
    let [a, b] = info.dwSize.X.to_le_bytes();
    let [c, d] = info.dwSize.Y.to_le_bytes();
    [a, b, c, d]
}
fn size(bytes: &[u8]) -> PtySize {
    PtySize {
        cols: u16::from_le_bytes([bytes[0], bytes[1]]).clamp(1, 512),
        rows: u16::from_le_bytes([bytes[2], bytes[3]]).clamp(1, 256),
        pixel_width: 0,
        pixel_height: 0,
    }
}

pub(in crate::sandbox) fn proxy(request: Request, control: &mut Stream) -> anyhow::Result<i32> {
    let mut pipe = connect()?;
    let payload = serde_json::to_vec(&request)?;
    anyhow::ensure!(payload.len() <= MAX_REQUEST);
    pipe.write_all(&[SPAWN])?;
    pipe.write_all(&(payload.len() as u32).to_le_bytes())?;
    pipe.write_all(&payload)?;
    let pty = io::stdin().is_terminal() && io::stdout().is_terminal();
    let mut dims = [0; 4];
    if pty {
        unsafe {
            anyhow::ensure!(
                SetConsoleMode(
                    GetStdHandle(STD_INPUT_HANDLE),
                    ENABLE_VIRTUAL_TERMINAL_INPUT
                ) != 0
            );
            anyhow::ensure!(
                SetConsoleMode(
                    GetStdHandle(STD_OUTPUT_HANDLE),
                    ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING
                ) != 0
            );
        }
        dims = dimensions();
        anyhow::ensure!(dims != [0; 4]);
    }
    pipe.write_all(&dims)?;
    let mut ack = [0];
    pipe.read_exact(&mut ack)?;
    if ack != [ACCEPTED] {
        control.write_all(&[crate::sandbox::native::BROKER_FAILED])?;
        return Ok(125);
    }
    control.write_all(&[crate::sandbox::native::STARTED])?;
    let sender = Arc::new(Mutex::new(pipe.duplicate()?));
    pump(io::stdin(), sender.clone(), INPUT);
    if pty {
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_millis(100));
                let current = dimensions();
                if current != dims && current != [0; 4] {
                    if send(&sender, RESIZE, &current).is_err() {
                        break;
                    }
                    dims = current;
                }
            }
        });
    }
    let mut buf = [0; BLOCK];
    loop {
        let (kind, len) = receive(&mut pipe, &mut buf)?;
        match kind {
            OUTPUT => {
                io::stdout().write_all(&buf[..len])?;
                io::stdout().flush()?;
            }
            ERROR => io::stderr().write_all(&buf[..len])?,
            EXIT if len == 4 => return Ok(i32::from_le_bytes(buf[..4].try_into()?)),
            _ => anyhow::bail!("invalid broker output"),
        }
    }
}

pub(in crate::sandbox) fn run() -> anyhow::Result<i32> {
    anyhow::ensure!(!private::app_container()?);
    let mut pipe = Stream::new(File::from(io::stdout().as_handle().try_clone_to_owned()?));
    let request: Request = serde_json::from_reader(io::stdin().take(MAX_REQUEST as u64 + 1))?;
    let mut dims = [0; 4];
    pipe.read_exact(&mut dims)?;
    anyhow::ensure!(matches!(
        request.rules,
        super::super::Plan::Local {
            delegate: false,
            ..
        }
    ));
    let mut normal = None;
    let mut terminal = None;
    let mut master = None;
    let (input, output, error) = if dims == [0; 4] {
        let target = super::super::prepare_target(request)?;
        let mut child = v1::spawn(target.request, Default::default())?;
        let streams = (
            child.take_stdin().unwrap(),
            child.take_stdout().unwrap(),
            child.take_stderr(),
        );
        normal = Some(child);
        streams
    } else {
        // ProcessContainer 不支持 SDK 的 spawn_with_pty；与普通工作区一样，先让受信启动器接入 ConPTY。
        anyhow::ensure!(!request.worker);
        let pair = native_pty_system().openpty(size(&dims))?;
        let entry = std::env::current_exe()?.canonicalize()?;
        let mut command = super::super::command(&entry, &request.rules)?;
        command
            .arg(crate::sandbox::native::ENTRY)
            .arg(std::process::id().to_string());
        let mut channel = super::super::Channel::prepare(&mut command)?;
        let child = pair.slave.spawn_command(super::super::terminal(&command))?;
        drop(pair.slave);
        let mut writer = pair.master.take_writer()?;
        super::super::initialize_terminal(&mut writer)?;
        let pid = child
            .process_id()
            .ok_or_else(|| io::Error::other("missing terminal PID"))?;
        let mut control = channel.connect(pid)?;
        super::super::verify_peer(pid, &entry)?;
        crate::sandbox::native::authorize_terminal(&mut control, &request)?;
        let streams = (writer, pair.master.try_clone_reader()?, None);
        terminal = Some(child);
        master = Some(pair.master);
        streams
    };
    pipe.write_all(&[ACCEPTED])?;
    let sender = Arc::new(Mutex::new(pipe.duplicate()?));
    let output = pump(output, sender.clone(), OUTPUT);
    let error = error.map(|e| pump(e, sender.clone(), ERROR));
    let master = Arc::new(Mutex::new(master));
    let resize = master.clone();
    thread::spawn(move || {
        let mut input = Some(input);
        let mut buf = [0; BLOCK];
        while let Ok((kind, len)) = receive(&mut pipe, &mut buf) {
            match (kind, len) {
                (INPUT, 0) => input = None,
                (INPUT, _) => {
                    if let Some(writer) = &mut input
                        && writer.write_all(&buf[..len]).is_err()
                    {
                        input = None;
                    }
                }
                (RESIZE, 4) => {
                    if let Some(pty) = &*resize.lock().unwrap() {
                        let _ = pty.resize(size(&buf));
                    }
                }
                _ => break,
            }
        }
        std::process::exit(125);
    });
    let status = match (normal, terminal) {
        (Some(mut child), _) => child.wait()?,
        (_, Some(mut child)) => WaitResult::Exited(child.wait()?.exit_code() as i32),
        _ => unreachable!(),
    };
    master.lock().unwrap().take();
    let _ = output.join();
    if let Some(error) = error {
        let _ = error.join();
    }
    let code = match status {
        WaitResult::Exited(code) => code,
        WaitResult::TimedOut => 124,
    };
    send(&sender, EXIT, &code.to_le_bytes())?;
    Ok(0)
}
