//! Client for calls from the unprivileged daemon to the root helper.
//!
//! # Transport
//!
//! The helper socket grants access to privileged operations. Each [`HelperClient`] uses one
//! AF_UNIX connection and speaks the seven commands in [`tp_helperproto`]. Each method sends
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
//! Each request borrows the client mutably until the exchange completes, including both reads.
//!
//! # Cancellation and `read_exact`
//!
//! Dropping an `AsyncReadExt::read_exact` future partway through a frame loses the bytes it has
//! already consumed. The next read can then mistake the body for a length prefix and report a
//! JSON error. The stream stays out of sync.
//!
//! Cancel a read only when also dropping its connection. Each cleanup attempt opens a new stream.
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

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use tokio::io::{AsyncReadExt, AsyncWriteExt, Interest};
use tokio::net::UnixStream;

use tp_contract::error::{internal, ErrorBody, ErrorCode};
use tp_contract::MAX_FRAME_BYTES;
use tp_helperproto::{
    decode_response, encode_request, Request, Response, SessionRef, TunUpArgs,
    HELPER_PROTOCOL_VERSION,
};

/// Only the session identity is stored here. The privileged helper owns the rollback snapshot.
pub(super) struct TunCleanup {
    record: PathBuf,
    pub(super) socket: PathBuf,
}

impl TunCleanup {
    pub(super) fn new(state_dir: &Path, socket: &Path) -> Self {
        Self {
            record: state_dir.join("tun-session.json"),
            socket: socket.to_owned(),
        }
    }

    pub(super) fn remember(&self, session: &SessionRef) -> Result<(), ErrorBody> {
        crate::write_json(&self.record, session)
    }

    /// Keep the record until the helper confirms cleanup. Each attempt uses a new connection.
    pub(super) async fn release(&self) -> Result<(), ErrorBody> {
        let contents = match std::fs::read(&self.record) {
            Ok(contents) => contents,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(crate::file_error(&self.record, e)),
        };
        let owned: SessionRef =
            serde_json::from_slice(&contents).map_err(|e| crate::file_error(&self.record, e))?;
        let cleanup = async {
            let (mut helper, active) = HelperClient::connect(&self.socket).await?;
            // A newer session belongs to another connection. An empty helper may still have our snapshot.
            if active.is_none() || active.as_ref() == Some(&owned) {
                helper.tun_down(&owned).await?;
            }
            Ok(())
        };
        tokio::time::timeout(std::time::Duration::from_secs(20), cleanup)
            .await
            .map_err(|_| {
                ErrorBody::new(
                    ErrorCode::HelperUnavailable,
                    "Timed out waiting for TUN cleanup",
                )
            })??;
        std::fs::remove_file(&self.record).map_err(|e| crate::file_error(&self.record, e))
    }
}

/// Ancillary buffer size for receiving an SCM_RIGHTS descriptor.
/// CMSG_SPACE(sizeof(RawFd)) fits in 32 bytes on Linux and macOS. Allocate 64 for alignment but
/// advertise space for a single descriptor. Excess ancillary data sets MSG_CTRUNC and becomes an
/// explicit error.
const CONTROL_SPACE: usize = 64;

/// One AF_UNIX stream with one request in flight.
#[derive(Debug)]
pub struct HelperClient {
    stream: UnixStream,
}

impl HelperClient {
    /// Connect and verify the protocol version with a Status handshake.
    /// Status checks the helper protocol without altering system state.
    pub async fn connect(socket_path: &Path) -> Result<(Self, Option<SessionRef>), ErrorBody> {
        Self::handshake(socket_path, UnixStream::connect(socket_path).await).await
    }

    /// Only a new tunnel may race the helper's first launch. Cleanup opens its socket directly.
    pub(super) async fn connect_for_tun(socket_path: &Path) -> Result<Self, ErrorBody> {
        #[cfg(target_os = "macos")]
        let stream = tp_helperproto::ready::connect(socket_path).await;
        #[cfg(not(target_os = "macos"))]
        let stream = UnixStream::connect(socket_path).await;
        Self::handshake(socket_path, stream)
            .await
            .map(|(client, _)| client)
    }

    async fn handshake(
        socket_path: &Path,
        stream: std::io::Result<UnixStream>,
    ) -> Result<(Self, Option<SessionRef>), ErrorBody> {
        let stream = stream.map_err(|e| {
            ErrorBody::new(
                ErrorCode::HelperUnavailable,
                format!(
                    "Could not connect to helper socket {}: {e}",
                    socket_path.display()
                ),
            )
        })?;
        let mut client = Self { stream };

        match client.exchange(Request::Status).await? {
            Response::Status {
                version,
                active_session,
            } => {
                if version != HELPER_PROTOCOL_VERSION {
                    return Err(ErrorBody::new(
                        ErrorCode::HelperUnavailable,
                        format!(
                            "Helper protocol version mismatch: helper={version}, daemon={HELPER_PROTOCOL_VERSION}"
                        ),
                    ).with_detail(serde_json::json!({ "reason": "helper_version_mismatch" })));
                }
                Ok((client, active_session))
            }
            other => Err(unexpected_response("Status", &other)),
        }
    }

    /// Discover the physical uplink for Xray's direct outbound interface binding.
    /// The helper owns physical route discovery and needs the same information for TunUp. Query it
    /// before writing the configuration. Using a guessed interface could send direct traffic over
    /// the wrong uplink.
    pub async fn discover_physical(
        &mut self,
    ) -> Result<(String, Option<std::net::IpAddr>), ErrorBody> {
        match self.exchange(Request::DiscoverPhysical).await? {
            Response::PhysicalUplink { interface, gateway } => Ok((interface, gateway)),
            other => Err(unexpected_response("DiscoverPhysical", &other)),
        }
    }

    /// Create the TUN session (first startup phase).
    pub async fn tun_up(&mut self, args: TunUpArgs) -> Result<SessionRef, ErrorBody> {
        match self.exchange(Request::TunUp { args }).await? {
            Response::TunUp { session } => Ok(session),
            other => Err(unexpected_response("TunUp", &other)),
        }
    }

    /// Read the TakeTunFd response frame, then receive the utun descriptor via SCM_RIGHTS.
    /// The caller owns and closes this copy. The helper retains its reference, and utun survives
    /// until every copy is closed.
    pub async fn take_tun_fd(&mut self, session: &SessionRef) -> Result<OwnedFd, ErrorBody> {
        write_request(
            &mut self.stream,
            &Request::TakeTunFd {
                session: session.clone(),
            },
        )
        .await?;
        let returned = match read_response(&mut self.stream).await? {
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
        let socket = self.stream.as_raw_fd();
        self.stream
            .async_io(Interest::READABLE, move || recv_fd_once(socket))
            .await
            .map_err(|e| io_error("Could not receive utun descriptor via SCM_RIGHTS", e))
    }

    /// Commit default routes (second startup phase, idempotent on the helper).
    pub async fn commit_routes(&mut self, session: &SessionRef) -> Result<(), ErrorBody> {
        match self
            .exchange(Request::CommitRoutes {
                session: session.clone(),
            })
            .await?
        {
            Response::Ok => Ok(()),
            other => Err(unexpected_response("CommitRoutes", &other)),
        }
    }

    /// Tear down the session and restore routes and DNS.
    pub async fn tun_down(&mut self, session: &SessionRef) -> Result<(), ErrorBody> {
        match self
            .exchange(Request::TunDown {
                session: session.clone(),
            })
            .await?
        {
            Response::Ok => Ok(()),
            other => Err(unexpected_response("TunDown", &other)),
        }
    }

    /// Undo incomplete changes after a crash. Return the restored interface, or None if there were
    /// no changes.
    /// The helper restores stale state at startup. Keep the request available for a future explicit
    /// network-repair operation.
    #[allow(dead_code)]
    pub async fn restore_stale(&mut self, state_dir: &str) -> Result<Option<String>, ErrorBody> {
        match self
            .exchange(Request::RestoreStale {
                state_dir: state_dir.to_string(),
            })
            .await?
        {
            Response::RestoreStale { interface } => Ok(interface),
            other => Err(unexpected_response("RestoreStale", &other)),
        }
    }

    /// Write one request and read one response, converting helper errors to Err.
    async fn exchange(&mut self, request: Request) -> Result<Response, ErrorBody> {
        write_request(&mut self.stream, &request).await?;
        match read_response(&mut self.stream).await? {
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
fn recv_fd_once(socket: RawFd) -> std::io::Result<OwnedFd> {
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
                    // SCM_RIGHTS installed a new descriptor owned by this process.
                    return Ok(OwnedFd::from_raw_fd(fd));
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
        ErrorBody::new(
            ErrorCode::Io,
            format!("{what}: peer closed the connection before the frame was complete"),
        )
    } else {
        io_error(what, error)
    }
}

fn io_error(what: impl std::fmt::Display, error: std::io::Error) -> ErrorBody {
    ErrorBody::new(ErrorCode::Io, format!("{what}: {error}"))
}

/// An unexpected response variant is a protocol error.
fn unexpected_response(expected: &str, actual: &Response) -> ErrorBody {
    internal(format!(
        "Unexpected helper response to {expected} (expected {expected}, got {actual:?})"
    ))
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
        assert_eq!(
            read_one_byte(received.as_raw_fd()),
            b'x',
            "received descriptor must refer to the same pipe"
        );

        // SAFETY: F_GETFD reads descriptor flags.
        let flags = unsafe { libc::fcntl(received.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0, "F_GETFD should succeed");
        assert_eq!(
            flags & libc::FD_CLOEXEC,
            libc::FD_CLOEXEC,
            "received descriptor must have FD_CLOEXEC"
        );

        // SAFETY: close the two original pipe descriptors.
        unsafe {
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
        tp_helperproto::decode_request(&frame).unwrap()
    }

    async fn write_response_frame(stream: &mut UnixStream, response: &Response) {
        let frame = tp_helperproto::encode_response(response).unwrap();
        stream.write_all(&frame).await.unwrap();
        stream.flush().await.unwrap();
    }

    /// take_tun_fd must read the frame and then return the descriptor it receives.
    #[tokio::test]
    async fn take_tun_fd_reads_the_frame_before_the_fd() {
        let (helper_side, daemon_side) = UnixStream::pair().unwrap();
        let session = SessionRef {
            id: "sess-1".into(),
            interface: "utun4".into(),
        };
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

        let mut client = HelperClient {
            stream: daemon_side,
        };
        let fd = client
            .take_tun_fd(&expected)
            .await
            .expect("receive descriptor");
        assert_eq!(
            read_one_byte(fd.as_raw_fd()),
            b'x',
            "received descriptor must refer to the pipe written by the helper"
        );
        helper.await.unwrap();
    }

    fn daemon_config(tag: &str) -> crate::DaemonConfig {
        let dir = std::env::temp_dir().join(format!("tp-tun-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        crate::DaemonConfig {
            socket_path: dir.join("s"),
            subscription_file: dir.join("subscription.txt"),
            state_dir: dir,
            xray_bin: "xray".into(),
            log_level: tp_contract::model::LogLevel::Info,
            probe_url: String::new(),
        }
    }

    async fn accept_status(
        listener: &tokio::net::UnixListener,
        active: Option<&SessionRef>,
    ) -> UnixStream {
        let (mut stream, _) = listener.accept().await.unwrap();
        assert_eq!(read_request_frame(&mut stream).await, Request::Status);
        let status = Response::Status {
            version: HELPER_PROTOCOL_VERSION,
            active_session: active.cloned(),
        };
        write_response_frame(&mut stream, &status).await;
        stream
    }

    /// The menu needs to distinguish an update from a missing background permission.
    #[tokio::test]
    async fn incompatible_helper_reports_version_mismatch() {
        let config = daemon_config("version");
        let socket = config.state_dir.join("h");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let older_helper = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            assert_eq!(read_request_frame(&mut stream).await, Request::Status);
            let status = Response::Status {
                version: HELPER_PROTOCOL_VERSION - 1,
                active_session: None,
            };
            write_response_frame(&mut stream, &status).await;
        };
        let (result, ()) = tokio::join!(HelperClient::connect(&socket), older_helper);
        let error = result.unwrap_err();
        assert_eq!(error.code, ErrorCode::HelperUnavailable);
        assert_eq!(error.detail.unwrap()["reason"], "helper_version_mismatch");
        std::fs::remove_dir_all(config.state_dir).unwrap();
    }

    /// A queued switch keeps the mode of the session active when the switch runs.
    #[tokio::test]
    async fn queued_switch_uses_the_current_session() {
        use tp_contract::model::{NodeId, RunMode, Stage, Topic};
        use tp_contract::protocol::{Event, Outcome, Response};
        let mut config = daemon_config("queued-switch");
        config.xray_bin = config.state_dir.join("missing-xray");
        std::fs::write(
            &config.subscription_file,
            "vless://11111111-1111-1111-1111-111111111111@127.0.0.1:443?encryption=none#Test",
        )
        .unwrap();
        let daemon =
            crate::Daemon::bootstrap_with_helper(config.clone(), &config.state_dir.join("h"))
                .await
                .unwrap();
        let shared = &daemon.shared;
        let target = shared.list_nodes().await[0].id.clone();
        let connected = |mode| tp_state::State::Connected {
            mode,
            node_id: NodeId::new("original"),
            pid: 1,
            ready_at_ms: 1,
            connected_since_ms: 1,
        };
        let gate = shared.session_gate.acquire().await.unwrap();
        *shared.state.lock().await = connected(RunMode::Tun);
        let mut states = shared.bus.subscribe(&[Topic::State]);
        let reply = shared
            .begin_connect_intent(target.clone(), crate::flow::Intent::Switch)
            .await;
        assert!(matches!(
            reply,
            Outcome::Ok {
                response: Response::Accepted
            }
        ));
        *shared.state.lock().await = connected(RunMode::Proxy);
        drop(gate);

        let event = tokio::time::timeout(std::time::Duration::from_secs(3), states.recv())
            .await
            .unwrap();
        assert!(
            matches!(event, Some(Event::State { view }) if view.stage == Stage::Connecting
            && view.mode == Some(RunMode::Proxy) && view.node_id == Some(target))
        );
        let _finished = shared.session_gate.acquire().await.unwrap();
        std::fs::remove_dir_all(config.state_dir).unwrap();
    }

    /// Shutdown interrupts disconnect retries. If its final cleanup fails, the next launch finishes it.
    #[tokio::test]
    async fn restart_finishes_failed_shutdown() {
        let config = daemon_config("shutdown");
        let socket = config.state_dir.join("h");
        let daemon = crate::Daemon::bootstrap_with_helper(config.clone(), &socket)
            .await
            .unwrap();
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let owned = SessionRef {
            id: "session".into(),
            interface: "utun-test".into(),
        };
        daemon.shared.tun.remember(&owned).unwrap();

        let (shutdown, stopping) = tokio::sync::oneshot::channel();
        let service = async {
            daemon.shared.begin_disconnect_intent();
            let error = daemon
                .bind()
                .await
                .unwrap()
                .serve(stopping)
                .await
                .unwrap_err();
            assert_eq!(error.message, "DNS restore failed");
            let restarted = crate::Daemon::bootstrap_with_helper(config.clone(), &socket)
                .await
                .unwrap();
            assert!(!restarted.shared.tun.record.exists());
        };
        let helper = async {
            let down = Request::TunDown {
                session: owned.clone(),
            };
            let mut interrupted = accept_status(&listener, Some(&owned)).await;
            assert_eq!(read_request_frame(&mut interrupted).await, down);
            drop(interrupted);
            shutdown.send(()).unwrap();

            let mut first = accept_status(&listener, Some(&owned)).await;
            assert_eq!(read_request_frame(&mut first).await, down);
            assert!(
                matches!(crate::Daemon::bootstrap_with_helper(config.clone(), &socket).await,
                Err(error) if error.code == ErrorCode::Conflict)
            );
            let error = ErrorBody::new(ErrorCode::Io, "DNS restore failed");
            write_response_frame(&mut first, &Response::Error { error }).await;
            let mut next = accept_status(&listener, Some(&owned)).await;
            assert_eq!(read_request_frame(&mut next).await, down);
            write_response_frame(&mut next, &Response::Ok).await;
        };
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(service, helper)
        })
        .await
        .expect("startup should complete after rollback");
        std::fs::remove_dir_all(config.state_dir).unwrap();
    }

    /// Lose the route commit reply, then fail the first teardown attempt. The daemon must
    /// keep the session record and report the original startup error only after recovery.
    #[tokio::test]
    async fn failed_commit_waits_for_confirmed_teardown() {
        use std::os::unix::fs::PermissionsExt;
        use tp_contract::model::{RunMode, Stage};

        let mut config = daemon_config("commit");
        let socket = config.state_dir.join("h");
        config.xray_bin = config.state_dir.join("fake-xray");
        std::fs::write(
            &config.subscription_file,
            "trojan://test@127.0.0.1:443#test",
        )
        .unwrap();
        std::fs::write(
            &config.xray_bin,
            r#"#!/bin/sh
if [ "$1" = version ]; then echo fake-xray; exit 0; fi
exec python3 -c '
import json, signal, socket, sys
api = next(i for i in json.load(open(sys.argv[1]))["inbounds"] if i["tag"] == "api")
s = socket.socket()
s.bind((api["listen"], api["port"]))
s.listen()
signal.pause()
' "$3"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&config.xray_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let daemon = crate::Daemon::bootstrap_with_helper(config.clone(), &socket)
            .await
            .unwrap();
        let shared = &daemon.shared;
        shared.settings.lock().await.socks_listen = format!("127.0.0.1:{}", port - 1);
        let target = shared.list_nodes().await[0].id.clone();
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let helper = async {
            let session = SessionRef {
                id: "session".into(),
                interface: "utun-test".into(),
            };
            let mut stream = accept_status(&listener, None).await;
            assert_eq!(
                read_request_frame(&mut stream).await,
                Request::DiscoverPhysical
            );
            write_response_frame(
                &mut stream,
                &Response::PhysicalUplink {
                    interface: "en0".into(),
                    gateway: Some("192.0.2.1".parse().unwrap()),
                },
            )
            .await;
            assert!(matches!(
                read_request_frame(&mut stream).await,
                Request::TunUp { .. }
            ));
            write_response_frame(
                &mut stream,
                &Response::TunUp {
                    session: session.clone(),
                },
            )
            .await;
            assert_eq!(
                read_request_frame(&mut stream).await,
                Request::TakeTunFd {
                    session: session.clone()
                }
            );
            write_response_frame(
                &mut stream,
                &Response::TakeTunFd {
                    session: session.clone(),
                },
            )
            .await;
            let fd = std::fs::File::open("/dev/null").unwrap();
            send_fd(stream.as_raw_fd(), fd.as_raw_fd()).unwrap();
            assert_eq!(
                read_request_frame(&mut stream).await,
                Request::CommitRoutes {
                    session: session.clone()
                }
            );
            drop(stream);

            for reply in [
                Response::Error {
                    error: ErrorBody::new(ErrorCode::Io, "DNS restore failed"),
                },
                Response::Ok,
            ] {
                let mut cleanup = accept_status(&listener, Some(&session)).await;
                assert_eq!(
                    read_request_frame(&mut cleanup).await,
                    Request::TunDown {
                        session: session.clone()
                    }
                );
                assert_eq!(shared.snapshot_state().await.stage(), Stage::Disconnecting);
                assert!(shared.tun.record.exists());
                write_response_frame(&mut cleanup, &reply).await;
            }
        };
        let connect = shared.connect_flow(target, crate::flow::Intent::Connect(RunMode::Tun));
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            tokio::join!(connect, helper)
        })
        .await
        .expect("startup failure should finish after teardown");
        assert!(!shared.tun.record.exists());
        let tp_state::State::Disconnected {
            last_error: Some(error),
        } = shared.snapshot_state().await
        else {
            panic!("expected the original commit error")
        };
        assert_eq!(error.code, ErrorCode::Io);
        assert!(error.message.contains("peer closed"), "{error}");
        std::fs::remove_dir_all(config.state_dir).unwrap();
    }

    /// A crash stays Disconnecting until the helper restores the tunnel's network settings.
    #[tokio::test]
    async fn core_exit_waits_for_tunnel_cleanup() {
        use tp_contract::model::{NodeId, RunMode, Stage};
        let config = daemon_config("core-exit");
        let socket = config.state_dir.join("h");
        let daemon = crate::Daemon::bootstrap_with_helper(config.clone(), &socket)
            .await
            .unwrap();
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let owned = SessionRef {
            id: "session".into(),
            interface: "utun-test".into(),
        };
        daemon.shared.tun.remember(&owned).unwrap();
        *daemon.shared.state.lock().await = tp_state::State::Connected {
            mode: RunMode::Tun,
            node_id: NodeId::new("test"),
            pid: 123,
            ready_at_ms: 1,
            connected_since_ms: 1,
        };

        let helper = async {
            let down = Request::TunDown {
                session: owned.clone(),
            };
            let mut first = accept_status(&listener, Some(&owned)).await;
            assert_eq!(read_request_frame(&mut first).await, down);
            assert_eq!(
                daemon.shared.snapshot_state().await.stage(),
                Stage::Disconnecting
            );
            let error = ErrorBody::new(ErrorCode::Io, "DNS restore failed");
            write_response_frame(&mut first, &Response::Error { error }).await;

            let mut second = accept_status(&listener, Some(&owned)).await;
            assert_eq!(read_request_frame(&mut second).await, down);
            assert_eq!(
                daemon.shared.snapshot_state().await.stage(),
                Stage::Disconnecting
            );
            assert!(daemon.shared.tun.record.exists());
            write_response_frame(&mut second, &Response::Ok).await;
        };
        let crash = async {
            let (old_sender, old_core) = tokio::sync::mpsc::channel(1);
            drop(old_sender); // A switch already stopped this core and installed the replacement.
            daemon.shared.on_core_died(Some(1), &old_core).await;
            assert_eq!(
                daemon.shared.snapshot_state().await.stage(),
                Stage::Connected
            );
            assert!(daemon.shared.tun.record.exists());

            let (_sender, current_core) = tokio::sync::mpsc::channel(1);
            daemon.shared.on_core_died(Some(1), &current_core).await;
            assert!(
                !daemon.shared.tun.record.exists(),
                "Xray exited but the tunnel is still active"
            );
            let tp_state::State::Disconnected {
                last_error: Some(error),
            } = daemon.shared.snapshot_state().await
            else {
                panic!("expected the crash to be reported after cleanup")
            };
            assert_eq!(error.code, ErrorCode::CoreExitedEarly);
            let detail = error.detail.unwrap();
            assert_eq!(detail["exit_code"], 1);
            assert_eq!(detail["reason"], "connection_interrupted");
        };
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(crash, helper)
        })
        .await
        .expect("cleanup should finish after Xray exits");
        std::fs::remove_dir_all(config.state_dir).unwrap();
    }

    /// A single Disconnect recovers even if the helper restarts before it acknowledges teardown.
    #[tokio::test]
    async fn disconnect_after_helper_restart() {
        use tp_contract::model::{NodeId, RunMode, Stage};
        let config = daemon_config("disconnect");
        let socket = config.state_dir.join("h");
        let daemon = crate::Daemon::bootstrap_with_helper(config.clone(), &socket)
            .await
            .unwrap();
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let owned = SessionRef {
            id: "session".into(),
            interface: "utun-test".into(),
        };
        daemon.shared.tun.remember(&owned).unwrap();
        *daemon.shared.state.lock().await = tp_state::State::Connected {
            mode: RunMode::Tun,
            node_id: NodeId::new("test"),
            pid: 123,
            ready_at_ms: 1,
            connected_since_ms: 1,
        };

        let disconnect = async {
            daemon.shared.disconnect_flow().await;
            assert_eq!(
                daemon.shared.snapshot_state().await.stage(),
                Stage::Disconnected
            );
            assert!(!daemon.shared.tun.record.exists());
        };
        let helper = async {
            let down = Request::TunDown {
                session: owned.clone(),
            };
            let mut first = accept_status(&listener, Some(&owned)).await;
            assert_eq!(read_request_frame(&mut first).await, down);
            drop(first);
            assert_eq!(
                daemon.shared.snapshot_state().await.stage(),
                Stage::Disconnecting
            );
            // The new helper has lost its in-memory handle. Ask it to check the saved snapshot.
            let mut next = accept_status(&listener, None).await;
            assert_eq!(read_request_frame(&mut next).await, down);
            write_response_frame(&mut next, &Response::Ok).await;
        };
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            tokio::join!(disconnect, helper)
        })
        .await
        .expect("disconnect should complete over the new helper connection");
        drop(daemon);
        std::fs::remove_dir_all(config.state_dir).unwrap();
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

        let mut client = HelperClient {
            stream: daemon_side,
        };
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
        let original = ErrorBody::new(
            ErrorCode::PermissionDenied,
            "Peer signature verification failed",
        );
        let sent = original.clone();

        let helper = tokio::spawn(async move {
            let mut stream = helper_side;
            let _ = read_request_frame(&mut stream).await;
            write_response_frame(&mut stream, &Response::Error { error: sent }).await;
        });

        let mut client = HelperClient {
            stream: daemon_side,
        };
        let error = client
            .exchange(Request::Status)
            .await
            .expect_err("Response::Error must return Err");
        assert_eq!(error, original, "helper error must pass through unchanged");
        helper.await.unwrap();
    }
}
