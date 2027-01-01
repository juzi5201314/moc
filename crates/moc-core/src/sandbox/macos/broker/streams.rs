//! 描述符仅在两个已进入 Seatbelt 的进程之间传递。宿主不接收或打开调用者给出的文件。
use std::{
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
};

// 固定为三个标准流和一条启动控制通道，不接受可变数量的描述符。
type Descriptors = [RawFd; 4];
const SIZE: u32 = size_of::<Descriptors>() as u32;
#[repr(align(8))]
struct Buffer([u8; CAPACITY]);
const CAPACITY: usize = unsafe { libc::CMSG_SPACE(SIZE) } as usize;

fn transfer(pipe: &UnixStream, send: Option<Descriptors>) -> io::Result<Descriptors> {
    let mut buffer = Buffer([0; CAPACITY]);
    let mut byte = 1u8;
    let mut vec = libc::iovec {
        iov_base: (&raw mut byte).cast(),
        iov_len: 1,
    };
    // 两个缓冲区在系统调用期间保持有效。拒绝截断、非 SCM_RIGHTS 或多余的控制消息。
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut vec;
        msg.msg_iovlen = 1;
        msg.msg_control = buffer.0.as_mut_ptr().cast();
        msg.msg_controllen = libc::CMSG_SPACE(SIZE) as _;
        let hdr = libc::CMSG_FIRSTHDR(&msg);
        if let Some(fds) = send {
            (*hdr).cmsg_level = libc::SOL_SOCKET;
            (*hdr).cmsg_type = libc::SCM_RIGHTS;
            (*hdr).cmsg_len = libc::CMSG_LEN(SIZE) as _;
            libc::CMSG_DATA(hdr)
                .cast::<Descriptors>()
                .write_unaligned(fds);
            if libc::sendmsg(pipe.as_raw_fd(), &msg, 0) != 1 {
                return Err(io::Error::last_os_error());
            }
            return Ok(fds);
        }
        let n = libc::recvmsg(pipe.as_raw_fd(), &mut msg, 0);
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n != 1
            || byte != 1
            || msg.msg_flags & libc::MSG_CTRUNC != 0
            || libc::CMSG_FIRSTHDR(&msg).is_null()
            || (*hdr).cmsg_level != libc::SOL_SOCKET
            || (*hdr).cmsg_type != libc::SCM_RIGHTS
            || (*hdr).cmsg_len != libc::CMSG_LEN(SIZE) as _
            || !libc::CMSG_NXTHDR(&msg, hdr).is_null()
        {
            // 接收端是一次性启动器，异常时直接退出，由内核关闭全部已接收的描述符。
            return Err(io::Error::other("invalid nested workspace streams"));
        }
        Ok(libc::CMSG_DATA(hdr).cast::<Descriptors>().read_unaligned())
    }
}

pub(super) fn send(pipe: &UnixStream, control: &UnixStream) -> io::Result<()> {
    transfer(pipe, Some([0, 1, 2, control.as_raw_fd()])).map(|_| ())
}

pub(super) fn receive(pipe: &UnixStream) -> io::Result<UnixStream> {
    // 在启动器初始化线程和插件前执行。SCM_RIGHTS 已为每一项分配独立的新 fd。
    let fds = transfer(pipe, None)?.map(|fd| unsafe { OwnedFd::from_raw_fd(fd) });
    for (dest, source) in fds[..3].iter().enumerate() {
        if unsafe { libc::dup2(source.as_raw_fd(), dest as _) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let control = &fds[3];
    if unsafe { libc::fcntl(control.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let [_, _, _, control] = fds;
    super::super::timed(UnixStream::from(control))
}
