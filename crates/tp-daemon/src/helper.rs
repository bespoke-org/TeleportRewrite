//! Client for calls from the unprivileged daemon to the root helper.
//!
//! # Transport
//!
//! The helper socket grants access to privileged operations. Each [`HelperClient`] uses one
//! AF_UNIX connection and exchanges frames defined in [`tp_helperproto`]. Each method sends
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

use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};

use tokio::io::{AsyncReadExt, AsyncWriteExt, Interest};
use tokio::net::UnixStream;

use tp_contract::error::{internal, ErrorBody, ErrorCode};
use tp_contract::MAX_FRAME_BYTES;
use tp_helperproto::{
    decode_response, encode_request, recv_fd_once, Request, Response, SessionRef, TunUpArgs,
    HELPER_PROTOCOL_VERSION,
};

/// The privileged helper owns the rollback snapshot and the PF enable reference.
pub(super) struct TunCleanup {
    pub(super) protection: crate::protection::Protection,
    record: PathBuf,
    pub(super) socket: PathBuf,
}

impl TunCleanup {
    pub(super) fn new(state_dir: &Path, socket: &Path) -> Self {
        Self {
            protection: Default::default(),
            record: state_dir.join("tun-session.json"),
            socket: socket.to_owned(),
        }
    }

    pub(super) fn remember(&self, session: &SessionRef) -> Result<(), ErrorBody> {
        crate::storage::write_json(&self.record, session)
    }

    /// Keep the record until the helper confirms cleanup. Each attempt uses a new connection.
    pub(super) async fn release(&self) -> Result<(), ErrorBody> {
        let contents = match std::fs::read(&self.record) {
            Ok(contents) => contents,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(crate::storage::file_error(&self.record, e)),
        };
        let owned: SessionRef = serde_json::from_slice(&contents)
            .map_err(|e| crate::storage::file_error(&self.record, e))?;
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
        std::fs::remove_file(&self.record).map_err(|e| crate::storage::file_error(&self.record, e))
    }
}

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
    ) -> Result<tp_contract::model::PhysicalUplink, ErrorBody> {
        match self.exchange(Request::DiscoverPhysical).await? {
            Response::PhysicalUplink(uplink) => Ok(uplink),
            other => Err(unexpected_response("DiscoverPhysical", &other)),
        }
    }

    pub(super) async fn lost(&mut self) {
        let _ = self.stream.read(&mut [0]).await;
    }

    pub async fn tun_up(
        &mut self,
        args: TunUpArgs,
        owner: Option<String>,
    ) -> Result<SessionRef, ErrorBody> {
        match self.exchange(Request::TunUp { args, owner }).await? {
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
        let socket = self.stream.as_fd();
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

    /// Write one request and read one response, converting helper errors to Err.
    pub(super) async fn exchange(&mut self, request: Request) -> Result<Response, ErrorBody> {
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
pub(crate) mod tests {
    use super::*;

    use std::io::{PipeReader, Read, Write};
    use std::os::fd::AsRawFd;
    use tp_helperproto::send_fd;

    fn send_pipe(socket: &impl AsFd) {
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(b"x").unwrap();
        send_fd(socket.as_fd(), reader.as_fd()).unwrap();
    }

    fn assert_pipe(fd: OwnedFd) {
        let mut buf = [0];
        PipeReader::from(fd).read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"x");
    }

    /// The received descriptor refers to the same file and has FD_CLOEXEC. On macOS the receiver
    /// must set this flag itself.
    #[test]
    fn recv_fd_once_returns_the_sent_descriptor() {
        let (sender, receiver) = std::os::unix::net::UnixStream::pair().unwrap();
        send_pipe(&sender);
        let received = recv_fd_once(receiver.as_fd()).expect("receive descriptor");
        // SAFETY: F_GETFD reads descriptor flags.
        let flags = unsafe { libc::fcntl(received.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0, "F_GETFD should succeed");
        assert_eq!(
            flags & libc::FD_CLOEXEC,
            libc::FD_CLOEXEC,
            "received descriptor must have FD_CLOEXEC"
        );

        assert_pipe(received);
    }

    /// Read a request on the helper side of a test connection.
    pub(crate) async fn read_request_frame(stream: &mut UnixStream) -> Request {
        let mut header = [0_u8; 4];
        stream.read_exact(&mut header).await.unwrap();
        let len = u32::from_be_bytes(header) as usize;
        let mut frame = vec![0_u8; 4 + len];
        frame[..4].copy_from_slice(&header);
        stream.read_exact(&mut frame[4..]).await.unwrap();
        tp_helperproto::decode_request(&frame).unwrap()
    }

    pub(crate) async fn write_response_frame(stream: &mut UnixStream, response: &Response) {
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

            send_pipe(&stream);
        });

        let mut client = HelperClient {
            stream: daemon_side,
        };
        let fd = client
            .take_tun_fd(&expected)
            .await
            .expect("receive descriptor");
        assert_pipe(fd);
        helper.await.unwrap();
    }

    pub(crate) fn daemon_config(tag: &str) -> crate::DaemonConfig {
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

    pub(crate) async fn accept_status(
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
            .tun_up(
                TunUpArgs {
                    physical: tp_contract::model::PhysicalUplink {
                        interface: "en0".into(),
                        ipv4: Some([192, 0, 2, 1].into()),
                        ipv6: None,
                    },
                    addresses: vec!["198.18.0.1/15".into()],
                    mtu: 1420,
                    bypass_routes: Vec::new(),
                    default_routes: Vec::new(),
                    dns_servers: Vec::new(),
                },
                None,
            )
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
