//! Transfer one TUN descriptor in a separate message after the complete TakeTunFd frame.

use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};

const FD_SIZE: u32 = size_of::<RawFd>() as u32;
// SAFETY: CMSG_SPACE is a size calculation for one integer, including platform padding.
const SPACE: usize = unsafe { libc::CMSG_SPACE(FD_SIZE) } as usize;

fn with_message<T>(operation: impl FnOnce(&mut libc::msghdr) -> io::Result<T>) -> io::Result<T> {
    // Word storage aligns the cmsghdr on both Darwin and Linux.
    let mut control = [0usize; SPACE.div_ceil(size_of::<usize>())];
    let mut byte = 0u8;
    let mut iov = libc::iovec {
        iov_base: (&mut byte as *mut u8).cast(),
        iov_len: 1,
    };
    // SAFETY: zero initializes unused pointers, flags and platform-specific padding.
    // The operation finishes before the stack buffers go out of scope.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = SPACE as _;
    operation(&mut msg)
}

/// Send the descriptor without relinquishing the helper's own reference.
pub fn send_fd(socket: BorrowedFd<'_>, fd: BorrowedFd<'_>) -> io::Result<()> {
    with_message(|msg| {
        // SAFETY: the aligned control buffer holds one cmsghdr and one descriptor.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(msg);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(FD_SIZE) as _;
            libc::CMSG_DATA(header)
                .cast::<RawFd>()
                .write_unaligned(fd.as_raw_fd());
            match libc::sendmsg(socket.as_raw_fd(), msg, 0) {
                1 => Ok(()),
                -1 => Err(io::Error::last_os_error()),
                _ => Err(io::ErrorKind::WriteZero.into()),
            }
        }
    })
}

/// Receive after reading the response frame. WouldBlock leaves the socket ready for retry.
pub fn recv_fd_once(socket: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    with_message(|msg| {
        #[cfg(target_os = "linux")]
        let flags = libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC;
        #[cfg(not(target_os = "linux"))]
        let flags = libc::MSG_DONTWAIT;
        // SAFETY: advertise only a single fd, excluding trailing padding that could fit
        // another descriptor on Linux. recvmsg installs any returned fd in this process.
        unsafe {
            let len = libc::CMSG_LEN(FD_SIZE);
            msg.msg_controllen = len as _;
            match libc::recvmsg(socket.as_raw_fd(), msg, flags) {
                -1 => return Err(io::Error::last_os_error()),
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                _ => {}
            }
            let header = libc::CMSG_FIRSTHDR(msg);
            if header.is_null()
                || (*header).cmsg_level != libc::SOL_SOCKET
                || (*header).cmsg_type != libc::SCM_RIGHTS
                || (*header).cmsg_len as usize != len as usize
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Missing SCM_RIGHTS descriptor",
                ));
            }
            let raw = libc::CMSG_DATA(header).cast::<RawFd>().read_unaligned();
            if raw < 0 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let fd = OwnedFd::from_raw_fd(raw);
            if msg.msg_flags & libc::MSG_CTRUNC != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Truncated SCM_RIGHTS message",
                ));
            }
            #[cfg(not(target_os = "linux"))]
            if libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(fd)
        }
    })
}
