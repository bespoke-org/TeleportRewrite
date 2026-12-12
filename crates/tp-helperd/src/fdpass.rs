//! Send descriptors using `SCM_RIGHTS` and read peer credentials and audit tokens.
//!
//! # Send the frame before the descriptor
//!
//! On macOS, an AF_UNIX `socketpair` using `SOCK_SEQPACKET` fails with `EPROTONOSUPPORT`. The
//! descriptor travels in a separate one-byte `SCM_RIGHTS` message immediately after its response.
//!
//! > Allow only one request in flight per connection. After sending `TakeTunFd`, the client
//! > must read the complete `Response::TakeTunFd` frame before receiving the descriptor.
//!
//! [`crate::server`] calls `write_all` and `flush` on the response frame, then calls `sendmsg`. Both
//! messages travel on the same `SOCK_STREAM` connection, so another frame cannot intervene.
//!
//! # Descriptor ownership
//!
//! `sendmsg(SCM_RIGHTS)` asks the kernel to duplicate a descriptor in the receiving process.
//! Until `TakeTunFd`, the helper owns the only reference. Closing it early would destroy the utun.
//! Afterward the datapath has its own reference. The helper retains its descriptor until
//! `TunDown`, and the interface disappears once every reference closes.
//!
//! # Peer identity
//!
//! A PID can be reused between lookup and signature validation. The kernel supplies an
//! unforgeable audit token for the connected peer. Pass it to
//! `SecCodeCopyGuestWithAttributes(kSecGuestAttributeAudit)`. Use [`peer_pid`] only for logging.

use std::os::fd::RawFd;

/// An audit_token_t contains eight u32 values (32 bytes).
pub const AUDIT_TOKEN_BYTES: usize = 8 * std::mem::size_of::<u32>();

/// Send one descriptor after its corresponding response frame.
/// This synchronous sendmsg carries one byte. On EAGAIN, fail and close the connection so a client
/// does not silently miss a promised descriptor.
pub fn send_fd(socket: RawFd, fd: RawFd) -> std::io::Result<()> {
    if socket < 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Negative socket descriptor",
        ));
    }
    if fd < 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Negative descriptor to send",
        ));
    }

    // Send one data byte with an SCM_RIGHTS control message.
    let byte = [0_u8];
    let mut iov = [libc::iovec {
        iov_base: byte.as_ptr() as *mut libc::c_void,
        iov_len: byte.len(),
    }];
    // Reserve space for CMSG_SPACE(sizeof(int)) for one descriptor.
    const CONTROL_SPACE: usize = 16;
    let mut control = [0_u8; CONTROL_SPACE];

    // SAFETY: the control buffer holds CMSG_SPACE(sizeof(RawFd)); the iovec points to a live byte
    // throughout the call. The caller provides a valid descriptor.
    unsafe {
        let msg = libc::msghdr {
            msg_name: std::ptr::null_mut(),
            msg_namelen: 0,
            msg_iov: iov.as_mut_ptr(),
            msg_iovlen: iov.len() as _,
            msg_control: control.as_mut_ptr() as *mut libc::c_void,
            msg_controllen: libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) as _,
            msg_flags: 0,
        };

        let cmsg = libc::CMSG_FIRSTHDR(&msg as *const libc::msghdr);
        if cmsg.is_null() {
            return Err(std::io::Error::other(
                "Could not construct SCM_RIGHTS control message",
            ));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
        std::ptr::copy_nonoverlapping(
            &fd as *const RawFd as *const u8,
            libc::CMSG_DATA(cmsg),
            std::mem::size_of::<RawFd>(),
        );

        let written = libc::sendmsg(socket, &msg as *const libc::msghdr, 0);
        if written < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Receive one descriptor.
/// The helper currently sends descriptors only. Keeping both sides together supports round-trip
/// tests. Call only when a descriptor is expected, such as after TakeTunFd, since this receive may
/// block.
#[allow(dead_code)]
pub fn recv_fd(socket: RawFd) -> std::io::Result<RawFd> {
    let mut byte = [0_u8; 1];
    let mut iov = [libc::iovec {
        iov_base: byte.as_mut_ptr() as *mut libc::c_void,
        iov_len: byte.len(),
    }];
    const CONTROL_SPACE: usize = 64;
    let mut control = [0_u8; CONTROL_SPACE];

    // SAFETY: the message fields point into stack buffers valid during recvmsg. The kernel writes
    // up to msg_controllen bytes in the control buffer.
    unsafe {
        let mut msg = libc::msghdr {
            msg_name: std::ptr::null_mut(),
            msg_namelen: 0,
            msg_iov: iov.as_mut_ptr(),
            msg_iovlen: iov.len() as _,
            msg_control: control.as_mut_ptr() as *mut libc::c_void,
            msg_controllen: CONTROL_SPACE as _,
            msg_flags: 0,
        };

        let read = libc::recvmsg(socket, &mut msg as *mut libc::msghdr, 0);
        if read < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "Peer closed the connection",
            ));
        }
        // Report truncated ancillary data as a descriptor transfer failure.
        if msg.msg_flags & libc::MSG_CTRUNC != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Control message truncated. Descriptor transfer failed.",
            ));
        }

        let mut cmsg = libc::CMSG_FIRSTHDR(&msg as *const libc::msghdr);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let mut fd: RawFd = -1;
                std::ptr::copy_nonoverlapping(
                    libc::CMSG_DATA(cmsg) as *const u8,
                    &mut fd as *mut RawFd as *mut u8,
                    std::mem::size_of::<RawFd>(),
                );
                if fd >= 0 {
                    // macOS has no MSG_CMSG_CLOEXEC. Set the flag manually to prevent inheritance
                    // across exec.
                    set_cloexec(fd);
                    return Ok(fd);
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg as *const libc::msghdr, cmsg);
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Peer did not attach a descriptor to this message",
        ))
    }
}

/// Try to set FD_CLOEXEC. Keep the descriptor even if this extra protection fails.
pub fn set_cloexec(fd: RawFd) {
    // SAFETY: fcntl only reads or writes descriptor flags.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }
}

/// Read the peer UID and GID with getpeereid.
/// This is the first access check. [`crate::trust`] verifies the code signature. getpeereid does
/// not return a PID.
pub fn peer_credentials(socket: RawFd) -> std::io::Result<(libc::uid_t, libc::gid_t)> {
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    // SAFETY: getpeereid writes only to the two supplied valid pointers.
    let rc = unsafe { libc::getpeereid(socket, &mut uid, &mut gid) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((uid, gid))
}

/// Read the peer PID for logging. PID reuse makes it unsuitable as a standalone identity.
/// Return None if the kernel does not provide this information.
pub fn peer_pid(socket: RawFd) -> Option<libc::pid_t> {
    let mut pid: libc::pid_t = -1;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: LOCAL_PEERPID writes into the supplied buffer, whose size initializes len.
    let rc = unsafe {
        libc::getsockopt(
            socket,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            &mut pid as *mut libc::pid_t as *mut libc::c_void,
            &mut len,
        )
    };
    if rc == 0 && pid > 0 {
        Some(pid)
    } else {
        None
    }
}

/// Read the peer's audit_token_t (eight u32 values).
/// Use the kernel token for signing checks. It identifies the connecting process despite PID reuse.
/// Require exactly 32 bytes: LOCAL_PEEREUUID (0x005) returns 16 and previously led to legitimate
/// peers being rejected. Use libc's LOCAL_PEERTOKEN (0x006) and validate its returned length.
pub fn peer_audit_token(socket: RawFd) -> std::io::Result<[u32; 8]> {
    let mut token = [0_u32; 8];
    let mut len = AUDIT_TOKEN_BYTES as libc::socklen_t;
    // SAFETY: the LOCAL_PEERTOKEN output buffer is the 32-byte token itself.
    let rc = unsafe {
        libc::getsockopt(
            socket,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            token.as_mut_ptr() as *mut libc::c_void,
            &mut len,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if len as usize != AUDIT_TOKEN_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "Peer audit token is {len} bytes (expected {AUDIT_TOKEN_BYTES}). Wrong socket option or unsupported LOCAL_PEERTOKEN; authorization denied"
            ),
        ));
    }
    Ok(token)
}
