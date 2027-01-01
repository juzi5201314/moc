//! 仅用于同一份启动器间的私有控制通道。错误帧有长度上限，不传命令、环境或子进程输出。
use std::io::{self, Read, Write};

const MAX_DETAIL: usize = 1024;

pub(in crate::sandbox) fn send(stream: &mut impl Write, reason: &str) -> io::Result<()> {
    let bytes = &reason.as_bytes()[..reason.floor_char_boundary(MAX_DETAIL)];
    stream.write_all(&[super::FAILED])?;
    stream.write_all(&(bytes.len() as u16).to_le_bytes())?;
    stream.write_all(bytes)
}

pub(super) fn receive(stream: &mut impl Read) -> io::Result<String> {
    let mut len = [0; 2];
    stream.read_exact(&mut len)?;
    let mut bytes = [0; MAX_DETAIL];
    let payload = bytes
        .get_mut(..usize::from(u16::from_le_bytes(len)))
        .ok_or_else(|| io::Error::other("oversized launcher error frame"))?;
    stream.read_exact(payload)?;
    Ok(String::from_utf8_lossy(payload).into_owned())
}

pub(in crate::sandbox) fn ready(stream: &mut impl Read, stage: &str) -> io::Result<()> {
    let mut reply = [0];
    stream
        .read_exact(&mut reply)
        .map_err(|e| io::Error::other(format!("{stage}: {e}")))?;
    match reply[0] {
        super::READY => Ok(()),
        super::FAILED => Err(io::Error::other(receive(stream)?)),
        code => Err(io::Error::other(format!(
            "{stage}: unexpected response {code}"
        ))),
    }
}

#[test]
fn policy_failure_preserves_os_error_and_bounds_the_frame() {
    let mut bytes = Vec::new();
    send(&mut bytes, "CreateProcessSecurityEnvironment: 0x800706D9").unwrap();
    let error = ready(&mut bytes.as_slice(), "policy").unwrap_err();
    assert!(error.to_string().contains("0x800706D9"));
    assert!(receive(&mut [0xff, 0xff].as_slice()).is_err());
    assert!(receive(&mut [3, 0, 1].as_slice()).is_err());
}
