//! 只由固定的自检入口返回。控制进程不把任意程序的退出码解释成隔离错误。
use crate::sandbox::ShellNetwork;

pub(super) const OUTSIDE: i32 = 11;
pub(super) const SECRET: i32 = 12;
pub(super) const READ_ONLY: i32 = 13;
pub(super) const LOOPBACK: i32 = 14;
pub(super) const SOCKET: i32 = 15;
pub(super) const TERMINAL: i32 = 16;
pub(super) const CHILD: i32 = 17;
pub(super) const VOLUME: i32 = 18;
pub(super) const PEER: i32 = 19;
pub(super) const BIND: i32 = 20;
pub(super) const CONNECT: i32 = 21;
pub(super) const WRITE: i32 = 22;
pub(super) const REGISTER: i32 = 23;
pub(super) const READY: i32 = 24;
pub(super) const CONTINUE: i32 = 25;
#[cfg(target_os = "macos")]
pub(super) const DELEGATION: i32 = 26;

pub(super) fn failure(code: u32, network: ShellNetwork, worker: bool) -> String {
    let reason = match code as i32 {
        OUTSIDE => "file outside workspace has unexpected read or write access",
        SECRET => "read-denied file is accessible",
        READ_ONLY => "read-only file has unexpected read or write access",
        LOOPBACK if network == ShellNetwork::Off => {
            "host loopback reachable while networking is disabled"
        }
        LOOPBACK => "cannot connect to host loopback listener",
        SOCKET => "restricted Unix socket is reachable",
        TERMINAL => "stdin or stdout does not match the requested terminal mode",
        CHILD if worker => "Worker unexpectedly allowed to create a subprocess",
        CHILD => "cannot run sandboxed child process",
        VOLUME => "unexpected access to an unapproved volume path",
        PEER => return moc_i18n::t!("core.sandbox.nested_peer").into_owned(),
        BIND => "cannot bind a listener on 127.0.0.1 inside the workspace",
        CONNECT => "cannot connect to the workspace's own loopback listener",
        WRITE => "cannot create file in writable probe directory",
        REGISTER => "cannot register nested workspace launcher",
        READY => "cannot create file check readiness marker",
        CONTINUE => "timed out waiting for file check continuation",
        #[cfg(target_os = "macos")]
        DELEGATION => "nested workspace inherited the outer broker endpoint",
        _ => return format!("sandbox probe process exited with code {code} (0x{code:08X})"),
    };
    format!("{reason} (probe {code})")
}
