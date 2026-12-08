//! Client for calls from the unprivileged daemon to the root helper.
//!
//! # Transport
//!
//! The helper socket grants access to privileged operations. Each [`HelperClient`] uses one
//! AF_UNIX connection and speaks the seven commands in [`xt_helperproto`]. Each method sends
//! one `Request` frame and reads one `Response` frame.
//!
//! # One request at a time
//!
//! macOS AF_UNIX returns `EPROTONOSUPPORT` for `SOCK_SEQPACKET`. The `TakeTunFd` reply therefore
//! sends the utun descriptor in a separate, one-byte `SCM_RIGHTS` message after the response frame.
//!
//! > Only one request may be in flight on a connection. The client must read the entire
//! > `Response::TakeTunFd` frame before receiving the descriptor.
//!
//! A [`tokio::sync::Mutex`] covers the full exchange, including both reads, even when tasks
//! share a client. See the helper's `fdpass` module for the sending side.
//!
//! # Cancellation and `read_exact`
//!
//! Dropping an `AsyncReadExt::read_exact` future partway through a frame loses the bytes it has
//! already consumed. The next read can then mistake the body for a length prefix and report a
//! JSON error. The stream stays out of sync.
//!
//! Callers in `flow.rs` await each operation to completion in one task. Before adding a
//! `tokio::select!` or a timeout, move the read buffer into the connection, as helperd does in
//! `FrameReader`.
//!
//! # Errors
//!
//! * Connection failures, rejected handshakes and version mismatches return
//!   [`ErrorCode::HelperUnavailable`].
//! * Read/write failures on an established connection, including peer closure, return [`ErrorCode::Io`].
//! * Local serialization failures, unexpected response variants and replies for another session
//!   return [`ErrorCode::Internal`].
//! * A helper `Response::Error { error }` passes its `ErrorBody` through unchanged. The UI uses
//!   the stable error code to select behavior and localized messages.
//!
//! # Platforms
//!
//! AF_UNIX and `SCM_RIGHTS` compile on Linux and macOS. Only macOS runs the helper and exposes its
//! socket.

use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;

use tokio::io::{AsyncReadExt, AsyncWriteExt, Interest};
use tokio::net::UnixStream;
use tokio::sync::Mutex;

use xt_contract::error::{internal, ErrorBody, ErrorCode};
use xt_contract::MAX_FRAME_BYTES;
use xt_helperproto::{
    decode_response, encode_request, Request, Response, SessionRef, TunUpArgs,
    HELPER_PROTOCOL_VERSION,
};

/// Ancillary buffer size for receiving an SCM_RIGHTS descriptor.
/// CMSG_SPACE(sizeof(RawFd)) fits in 32 bytes on Linux and macOS. Allocate 64 for alignment but
/// advertise space for a single descriptor. Excess ancillary data sets MSG_CTRUNC and becomes an
/// explicit error.
const CONTROL_SPACE: usize = 64;

/// One AF_UNIX stream with one request in flight.
/// The lock keeps the reply and its subsequent SCM_RIGHTS message together.
#[derive(Debug)]
pub struct HelperClient {
    stream: Mutex<UnixStream>,
}

impl HelperClient {
    /// Connect and verify the protocol version with a Status handshake.
    /// Status checks the helper protocol without altering system state.
    pub async fn connect(socket_path: &Path) -> Result<Self, ErrorBody> {
        let stream = UnixStream::connect(socket_path).await.map_err(|e| {
            ErrorBody::new(
                ErrorCode::HelperUnavailable,
                format!("Could not connect to helper socket {}: {e}", socket_path.display()),
            )
        })?;
        let client = HelperClient { stream: Mutex::new(stream) };

        match client.exchange(Request::Status).await? {
            Response::Status { version, active_session } => {
                if version != HELPER_PROTOCOL_VERSION {
                    return Err(ErrorBody::new(
                        ErrorCode::HelperUnavailable,
                        format!(
                            "Helper protocol version mismatch: helper={version}, daemon={HELPER_PROTOCOL_VERSION}"
                        ),
                    ));
                }
                if let Some(session) = active_session {
                    // A daemon restart can leave a session on the helper. Record this so a
                    // subsequent TunUp conflict is diagnosable.
                    tracing::info!(
                        session = %session.id,
                        interface = %session.interface,
                        "Helper already has an active TUN session"
                    );
                }
                Ok(client)
            }
            other => Err(unexpected_response("Status", &other)),
        }
    }

    /// Discover the physical uplink for Xray's direct outbound interface binding.
    /// The helper owns physical route discovery and needs the same information for TunUp. Query it
    /// before writing the configuration. Using a guessed interface could send direct traffic over
    /// the wrong uplink.
    pub async fn discover_physical(
        &self,
    ) -> Result<(String, Option<std::net::IpAddr>), ErrorBody> {
        match self.exchange(Request::DiscoverPhysical).await? {
            Response::PhysicalUplink { interface, gateway } => Ok((interface, gateway)),
            other => Err(unexpected_response("DiscoverPhysical", &other)),
        }
    }

    /// Create the TUN session (first startup phase).
    pub async fn tun_up(&self, args: TunUpArgs) -> Result<SessionRef, ErrorBody> {
        match self.exchange(Request::TunUp { args }).await? {
            Response::TunUp { session } => Ok(session),
            other => Err(unexpected_response("TunUp", &other)),
        }
    }

    /// Read the TakeTunFd response frame, then receive the utun descriptor via SCM_RIGHTS.
    /// The caller owns and closes this copy. The helper retains its reference, and utun survives
    /// until every copy is closed.
    pub async fn take_tun_fd(&self, session: &SessionRef) -> Result<RawFd, ErrorBody> {
        // Hold the lock across both reads to prevent a competing request between the frame and the
        // descriptor.
        let mut stream = self.stream.lock().await;
        write_request(&mut stream, &Request::TakeTunFd { session: session.clone() }).await?;
        let returned = match read_response(&mut stream).await? {
            Response::Error { error } => return Err(error),
            Response::TakeTunFd { session } => session,
            other => return Err(unexpected_response("TakeTunFd", &other)),
        };
        // Check the session before receiving its descriptor. Never hand off a descriptor for an
        // unknown session.
        if returned != *session {
            return Err(internal(format!(
                "Helper returned a different session: requested {} ({}), received {} ({})",
                session.id, session.interface, returned.id, returned.interface
            )));
        }

        // The descriptor follows the completed response frame.
        // The helper sends the frame and descriptor with separate syscalls. An immediate recvmsg
        // can return EAGAIN before the second syscall. async_io with MSG_DONTWAIT waits for
        // readability without blocking a Tokio worker.
        let socket = stream.as_raw_fd();
        stream
            .async_io(Interest::READABLE, move || recv_fd_once(socket))
            .await
            .map_err(|e| io_error("Could not receive utun descriptor via SCM_RIGHTS", e))
    }

    /// Commit default routes (second startup phase, idempotent on the helper).
    pub async fn commit_routes(&self, session: &SessionRef) -> Result<(), ErrorBody> {
        match self.exchange(Request::CommitRoutes { session: session.clone() }).await? {
            Response::Ok => Ok(()),
            other => Err(unexpected_response("CommitRoutes", &other)),
        }
    }

    /// Tear down the session and restore routes and DNS.
    pub async fn tun_down(&self, session: &SessionRef) -> Result<(), ErrorBody> {
        match self.exchange(Request::TunDown { session: session.clone() }).await? {
            Response::Ok => Ok(()),
            other => Err(unexpected_response("TunDown", &other)),
        }
    }

    /// Undo incomplete changes after a crash. Return the restored interface, or None if there were
    /// no changes.
    /// The helper restores stale state at startup. Keep the request available for a future explicit
    /// network-repair operation.
    #[allow(dead_code)]
    pub async fn restore_stale(&self, state_dir: &str) -> Result<Option<String>, ErrorBody> {
        match self
            .exchange(Request::RestoreStale { state_dir: state_dir.to_string() })
            .await?
        {
            Response::RestoreStale { interface } => Ok(interface),
            other => Err(unexpected_response("RestoreStale", &other)),
        }
    }

    /// Write one request and read one response, converting helper errors to Err.
    /// [`HelperClient::take_tun_fd`] handles its own frame and descriptor under the same lock.
    async fn exchange(&self, request: Request) -> Result<Response, ErrorBody> {
        let mut stream = self.stream.lock().await;
        write_request(&mut stream, &request).await?;
        match read_response(&mut stream).await? {
            Response::Error { error } => Err(error),
            other => Ok(other),
        }
    }
}

/// Write and flush a length-prefixed JSON request.
async fn write_request(stream: &mut UnixStream, request: &Request) -> Result<(), ErrorBody> {
    let bytes = encode_request(request)?;
    stream
        .write_all(&bytes)
        .await
        .map_err(|e| io_error("Could not write helper request frame", e))?;
    stream
        .flush()
        .await
        .map_err(|e| io_error("Could not flush helper request frame", e))
}

/// Read the four-byte length and payload, then validate it with decode_response.
/// The locked connection and sequential awaits are required for read_exact. See the module
/// documentation.
async fn read_response(stream: &mut UnixStream) -> Result<Response, ErrorBody> {
    let mut header = [0_u8; 4];
    stream
        .read_exact(&mut header)
        .await
        .map_err(|e| read_error("Could not read helper response frame length", e))?;
    let declared = u32::from_be_bytes(header);
    // Validate the header before allocating the payload. A length of 0xFFFFFFFF would request 4
    // GiB. The helper applies the same bound.
    if declared > MAX_FRAME_BYTES {
        return Err(internal(format!(
            "Helper response declares {declared} bytes, exceeding the {MAX_FRAME_BYTES}-byte limit. Reconnect to resynchronize."
        )));
    }
    let mut frame = vec![0_u8; 4 + declared as usize];
    frame[..4].copy_from_slice(&header);
    stream
        .read_exact(&mut frame[4..])
        .await
        .map_err(|e| read_error("Could not read helper response body", e))?;
    decode_response(&frame).map_err(|e| internal(format!("Could not decode helper response: {e}")))
}

/// Receive one descriptor from the socket using recvmsg with SCM_RIGHTS.
/// WouldBlock means no bytes were consumed. async_io waits for readability. Call only after reading
/// Response::TakeTunFd.
fn recv_fd_once(socket: RawFd) -> std::io::Result<RawFd> {
    let mut byte = [0_u8; 1];
    let mut iov = [libc::iovec {
        iov_base: byte.as_mut_ptr() as *mut libc::c_void,
        iov_len: byte.len(),
    }];
    let mut control = [0_u8; CONTROL_SPACE];

    // SAFETY: a zeroed msghdr has null pointers and zero lengths. The populated pointers reference
    // stack buffers valid until recvmsg returns. Zero-initialization accommodates targets with
    // private padding.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = iov.as_mut_ptr();
    msg.msg_iovlen = iov.len() as _;
    msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
    // CMSG_SPACE computes the required buffer size.
    let control_space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) };
    msg.msg_controllen = control_space as _;

    // SAFETY: the iovec and control buffer live through recvmsg. MSG_DONTWAIT also prevents
    // blocking if the socket mode changes.
    let read = unsafe { libc::recvmsg(socket, &mut msg as *mut libc::msghdr, libc::MSG_DONTWAIT) };
    if read < 0 {
        // try_io handles EAGAIN/EWOULDBLOCK by clearing readiness and waiting for the next
        // notification.
        return Err(std::io::Error::last_os_error());
    }
    if read == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "Peer closed the connection before delivering the descriptor",
        ));
    }
    // A truncated control message means the kernel discarded descriptor data. Report it explicitly.
    if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "SCM_RIGHTS control message was truncated. The utun descriptor was lost.",
        ));
    }

    // SAFETY: recvmsg initialized msg. CMSG traversal stays within the control buffer described by
    // msg_controllen.
    unsafe {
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
                    // macOS lacks MSG_CMSG_CLOEXEC. Set the flag on receipt to prevent descriptor
                    // inheritance. This hardening is best effort.
                    set_cloexec(fd);
                    return Ok(fd);
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg as *const libc::msghdr, cmsg);
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "Response frame had no following SCM_RIGHTS control message",
    ))
}

/// Set FD_CLOEXEC where possible without dropping the descriptor on failure.
fn set_cloexec(fd: RawFd) {
    // SAFETY: fcntl reads or writes descriptor flags without pointer arguments.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }
}

/// Give premature EOF a specific message. Preserve other read errors.
fn read_error(what: &str, error: std::io::Error) -> ErrorBody {
    if error.kind() == std::io::ErrorKind::UnexpectedEof {
        ErrorBody::new(ErrorCode::Io, format!("{what}: peer closed the connection before the frame was complete"))
    } else {
        io_error(what, error)
    }
}

fn io_error(what: impl std::fmt::Display, error: std::io::Error) -> ErrorBody {
    ErrorBody::new(ErrorCode::Io, format!("{what}: {error}"))
}

/// An unexpected response variant is a protocol error.
fn unexpected_response(expected: &str, actual: &Response) -> ErrorBody {
    internal(format!("Unexpected helper response to {expected} (expected {expected}, got {actual:?})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Send fd to socket via SCM_RIGHTS for tests of [`recv_fd_once`].
    fn send_fd(socket: RawFd, fd: RawFd) -> std::io::Result<()> {
        let byte = [0_u8; 1];
        let mut iov = [libc::iovec {
            iov_base: byte.as_ptr() as *mut libc::c_void,
            iov_len: byte.len(),
        }];
        let mut control = [0_u8; CONTROL_SPACE];

        // SAFETY: all message buffers live until sendmsg returns. The caller supplies a valid
        // descriptor.
        unsafe {
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = iov.as_mut_ptr();
            msg.msg_iovlen = iov.len() as _;
            msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
            msg.msg_controllen = libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) as _;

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

            let sent = libc::sendmsg(socket, &msg as *const libc::msghdr, 0);
            if sent < 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

    /// Create a pipe containing one byte and return both ends.
    fn one_byte_pipe() -> (RawFd, RawFd) {
        let mut pipe = [0 as RawFd; 2];
        // SAFETY: pipe writes two descriptors into this array.
        let rc = unsafe { libc::pipe(pipe.as_mut_ptr()) };
        assert_eq!(rc, 0, "pipe should succeed");
        // SAFETY: pipe[1] is a new, valid write end. A single byte fits in the pipe.
        let wrote = unsafe { libc::write(pipe[1], b"x".as_ptr() as *const libc::c_void, 1) };
        assert_eq!(wrote, 1, "expected to write one byte");
        (pipe[0], pipe[1])
    }

    fn read_one_byte(fd: RawFd) -> u8 {
        let mut buf = [0_u8; 1];
        // SAFETY: the caller owns the valid read end and the pipe contains one byte.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, 1) };
        assert_eq!(n, 1, "expected to read one byte");
        buf[0]
    }

    /// The received descriptor refers to the same file and has FD_CLOEXEC. On macOS the receiver
    /// must set this flag itself.
    #[test]
    fn recv_fd_once_returns_the_sent_descriptor() {
        let (sender, receiver) = std::os::unix::net::UnixStream::pair().unwrap();
        let (read_end, write_end) = one_byte_pipe();

        send_fd(sender.as_raw_fd(), read_end).expect("send descriptor");
        let received = recv_fd_once(receiver.as_raw_fd()).expect("receive descriptor");
        assert_eq!(read_one_byte(received), b'x', "received descriptor must refer to the same pipe");

        // SAFETY: F_GETFD reads descriptor flags.
        let flags = unsafe { libc::fcntl(received, libc::F_GETFD) };
        assert!(flags >= 0, "F_GETFD should succeed");
        assert_eq!(flags & libc::FD_CLOEXEC, libc::FD_CLOEXEC, "received descriptor must have FD_CLOEXEC");

        // SAFETY: close every descriptor created by this test.
        unsafe {
            libc::close(received);
            libc::close(read_end);
            libc::close(write_end);
        }
    }

    /// Read a request on the helper side of a test connection.
    async fn read_request_frame(stream: &mut UnixStream) -> Request {
        let mut header = [0_u8; 4];
        stream.read_exact(&mut header).await.unwrap();
        let len = u32::from_be_bytes(header) as usize;
        let mut frame = vec![0_u8; 4 + len];
        frame[..4].copy_from_slice(&header);
        stream.read_exact(&mut frame[4..]).await.unwrap();
        xt_helperproto::decode_request(&frame).unwrap()
    }

    async fn write_response_frame(stream: &mut UnixStream, response: &Response) {
        let frame = xt_helperproto::encode_response(response).unwrap();
        stream.write_all(&frame).await.unwrap();
        stream.flush().await.unwrap();
    }

    /// take_tun_fd must read the frame and then return the descriptor it receives.
    #[tokio::test]
    async fn take_tun_fd_reads_the_frame_before_the_fd() {
        let (helper_side, daemon_side) = UnixStream::pair().unwrap();
        let session = SessionRef { id: "sess-1".into(), interface: "utun4".into() };
        let expected = session.clone();

        let helper = tokio::spawn(async move {
            let mut stream = helper_side;
            let request = read_request_frame(&mut stream).await;
            assert!(
                matches!(&request, Request::TakeTunFd { .. }),
                "helperd expected TakeTunFd, got {request:?}"
            );
            // Protocol order: send the response frame before the descriptor.
            write_response_frame(&mut stream, &Response::TakeTunFd { session }).await;

            let (read_end, write_end) = one_byte_pipe();
            send_fd(stream.as_raw_fd(), read_end).expect("send descriptor");
            // SAFETY: close both descriptors created by this task. The daemon has its own pipe
            // descriptor.
            unsafe {
                libc::close(read_end);
                libc::close(write_end);
            }
        });

        let client = HelperClient { stream: Mutex::new(daemon_side) };
        let fd = client.take_tun_fd(&expected).await.expect("receive descriptor");
        assert_eq!(read_one_byte(fd), b'x', "received descriptor must refer to the pipe written by the helper");
        // SAFETY: the test owns and has finished using this descriptor.
        unsafe { libc::close(fd) };
        helper.await.unwrap();
    }

    /// An unexpected variant must produce Internal.
    #[tokio::test]
    async fn a_wrong_response_variant_is_not_a_silent_success() {
        let (helper_side, daemon_side) = UnixStream::pair().unwrap();
        let helper = tokio::spawn(async move {
            let mut stream = helper_side;
            let _ = read_request_frame(&mut stream).await;
            // Ok is the wrong variant for TunUp.
            write_response_frame(&mut stream, &Response::Ok).await;
        });

        let client = HelperClient { stream: Mutex::new(daemon_side) };
        let error = client
            .tun_up(TunUpArgs {
                addresses: vec!["198.18.0.1/15".into()],
                mtu: 1420,
                bypass_routes: Vec::new(),
                default_routes: Vec::new(),
                dns_servers: Vec::new(),
            })
            .await
            .expect_err("unexpected response must produce an error");
        assert_eq!(error.code, ErrorCode::Internal, "{error}");
        helper.await.unwrap();
    }

    /// A helper error must retain its code and message.
    #[tokio::test]
    async fn helper_errors_are_propagated_verbatim() {
        let (helper_side, daemon_side) = UnixStream::pair().unwrap();
        let original = ErrorBody::new(ErrorCode::PermissionDenied, "Peer signature verification failed");
        let sent = original.clone();

        let helper = tokio::spawn(async move {
            let mut stream = helper_side;
            let _ = read_request_frame(&mut stream).await;
            write_response_frame(&mut stream, &Response::Error { error: sent }).await;
        });

        let client = HelperClient { stream: Mutex::new(daemon_side) };
        let error = client
            .exchange(Request::Status)
            .await
            .expect_err("Response::Error must return Err");
        assert_eq!(error, original, "helper error must pass through unchanged");
        helper.await.unwrap();
    }
}
