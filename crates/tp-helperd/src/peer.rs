//! Peer identity.
//!
//! A PID can be reused between lookup and signature validation. The kernel supplies an
//! unforgeable audit token for the connected peer. Pass it to
//! `SecCodeCopyGuestWithAttributes(kSecGuestAttributeAudit)`. Use [`peer_pid`] only for logging.

use std::os::fd::RawFd;

/// An audit_token_t contains eight u32 values (32 bytes).
pub const AUDIT_TOKEN_BYTES: usize = 8 * std::mem::size_of::<u32>();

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
