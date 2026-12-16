//! AF_UNIX server and connection loop.
//!
//! # Framing
//!
//! `tp_ipc::Server` and `Connection` work with the daemon's `Frame`. The helper has an independently
//! versioned command set, `tp-helperproto`'s `Request` and `Response`. Both protocols prefix JSON
//! with a big-endian `u32` length. The helper's Tokio `UnixListener` uses two conventions from
//! `tp-ipc`:
//!
//! 1. Remove a stale socket only after checking its file type. Refuse directories and ordinary files.
//! 2. A canceled `read_exact` can lose previously read bytes. Keep partial reads in a connection-owned
//!    [`FrameReader`] so they survive a canceled future.
//!
//! # Connection lifecycle
//!
//! ```text
//! accept
//!   └─ trust::authorize(fd)          verify the peer before processing any command
//!        ├─ failure → send one Response::Error frame and close
//!        └─ success → FrameReader + OwnedWriteHalf
//!             └─ loop: read request → dispatch → write reply → send SCM_RIGHTS for TakeTunFd
//! ```
//!
//! Each accepted connection gets one Tokio task. Requests are infrequent and run one at a time.
//! This ensures the `TakeTunFd` response frame always precedes its descriptor (see [`crate::fdpass`]).

use std::os::fd::AsRawFd;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

use tp_contract::error::{bad_request, internal, ErrorBody, ErrorCode};
use tp_contract::MAX_FRAME_BYTES;
use tp_helperproto::{Request, Response, SessionRef};

use crate::dispatch::{self, SharedState};
use crate::fdpass;
use crate::trust::{self, TrustPolicy};

/// Read chunk size. The 1 MiB MAX_FRAME_BYTES limit applies independently.
const READ_CHUNK: usize = 8192;

/// Socket file permissions: root:admin, mode 0660.
/// Permissions filter out non-admin users before SecCode checks. Membership in admin alone does not
/// identify a trusted client.
const SOCKET_MODE: u32 = 0o660;

/// AF_UNIX server.
pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    /// Read-only peer authorization policy chosen at startup.
    policy: Arc<TrustPolicy>,
}

impl Server {
    /// Bind the listener and set the socket owner and mode to root:admin 0660.
    /// Remove a stale socket before bind to avoid EADDRINUSE. Refuse to replace symlinks,
    /// directories, and regular files.
    pub async fn bind(path: &Path, policy: Arc<TrustPolicy>) -> Result<Server, ErrorBody> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_socket() => {
                std::fs::remove_file(path).map_err(|e| {
                    io_error(
                        format!("Could not remove stale socket {}", path.display()),
                        e,
                    )
                })?;
                tracing::info!(path = %path.display(), "Removed stale socket file");
            }
            Ok(_) => {
                return Err(bad_request(format!(
                    "{} already exists and is not a socket. Refusing to replace it.",
                    path.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_error(format!("Could not inspect {}", path.display()), e)),
        }

        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir).map_err(|e| {
                    io_error(
                        format!("Could not create socket directory {}", dir.display()),
                        e,
                    )
                })?;
            }
        }

        let listener = UnixListener::bind(path)
            .map_err(|e| io_error(format!("Could not bind {}", path.display()), e))?;
        restrict_socket_permissions(path)?;

        Ok(Server {
            listener,
            path: path.to_path_buf(),
            policy,
        })
    }

    /// Accept and serve connections indefinitely.
    /// Keep serving after transient accept errors such as EMFILE. Descriptor exhaustion must not
    /// stop the privileged helper.
    pub async fn serve(&self, state: SharedState) -> Result<(), ErrorBody> {
        tracing::info!(path = %self.path.display(), "Helper ready");
        loop {
            match self.listener.accept().await {
                Ok((stream, _addr)) => {
                    let state = state.clone();
                    let policy = self.policy.clone();
                    tokio::spawn(async move {
                        if let Err(error) = handle_connection(stream, state, policy).await {
                            tracing::warn!(error = %error, "Connection handler returned an error");
                        }
                    });
                }
                Err(error) => {
                    tracing::warn!(error = %error, "Accept failed. Continuing to serve.");
                }
            }
        }
    }

    /// Remove the socket on shutdown. A missing socket is already clean.
    pub fn cleanup(&self) {
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(error = %e, path = %self.path.display(), "Could not remove socket file")
            }
        }
    }
}

/// Authenticate the peer before entering the request/response loop.
async fn handle_connection(
    mut stream: UnixStream,
    state: SharedState,
    policy: Arc<TrustPolicy>,
) -> Result<(), ErrorBody> {
    // Verify identity before handling any command.
    let raw = stream.as_raw_fd();
    let identity = match trust::authorize(raw, &policy) {
        Ok(identity) => identity,
        Err(error) => {
            // Try to send the rejection reason so a legitimate client can diagnose it. A
            // disconnected peer cannot receive the error.
            tracing::warn!(error = %error, "Rejecting peer and closing after error response");
            let _ = write_response(&mut stream, &Response::Error { error }).await;
            return Ok(());
        }
    };
    tracing::info!(
        uid = identity.uid,
        gid = identity.gid,
        pid = identity.pid,
        "Accepted connection"
    );

    let mut created = None;
    let result = serve_requests(stream, &mut created, |request| {
        dispatch::dispatch(&state, request)
    })
    .await;
    if let Some(session) = created {
        state.discard_unclaimed(&session)?;
    }
    result
}

async fn serve_requests(
    stream: UnixStream,
    created: &mut Option<SessionRef>,
    dispatch: impl Fn(Request) -> Result<dispatch::Outcome, ErrorBody>,
) -> Result<(), ErrorBody> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = FrameReader::new(read_half);

    loop {
        let request = match reader.next_request().await {
            Ok(request) => request,
            Err(error) => {
                // I/O errors end the connection. A malformed frame produces a protocol error
                // response before closing.
                if error.code == ErrorCode::Io {
                    tracing::debug!(error = %error, "Peer disconnected");
                } else {
                    tracing::warn!(error = %error, "Invalid helper frame. Closing connection.");
                    let _ = write_response(&mut write_half, &Response::Error { error }).await;
                }
                return Ok(());
            }
        };

        match dispatch(request) {
            Ok(outcome) => {
                // Remember it before writing: the daemon may never receive the TunUp reply.
                if let Response::TunUp { session } = &outcome.response {
                    *created = Some(session.clone());
                }
                // Send the response frame before its descriptor (see fdpass).
                write_response(&mut write_half, &outcome.response).await?;
                if let Some(fd) = outcome.fd {
                    let socket = write_half.as_ref().as_raw_fd();
                    fdpass::send_fd(socket, fd.as_raw_fd()).map_err(|e| {
                        io_error("Could not send utun descriptor with sendmsg(SCM_RIGHTS)", e)
                    })?;
                }
            }
            Err(error) => {
                // Return a structured error on command failure and keep the connection open for the
                // next request.
                tracing::warn!(error = %error, "Command rejected");
                write_response(&mut write_half, &Response::Error { error }).await?;
            }
        }
    }
}

/// Connection-owned read buffer for cancellation safety.
/// A select branch may cancel next_request midway through a frame. Store all bytes returned by the
/// cancellation-safe AsyncReadExt::read directly in the connection buffer to avoid losing framing
/// on the next call.
struct FrameReader<R> {
    reader: R,
    buffer: Vec<u8>,
}

impl<R> FrameReader<R>
where
    R: AsyncRead + Unpin,
{
    fn new(reader: R) -> Self {
        FrameReader {
            reader,
            buffer: Vec::new(),
        }
    }

    /// Read the next request. Premature EOF, including a partially received frame, returns an Io
    /// error.
    async fn next_request(&mut self) -> Result<Request, ErrorBody> {
        loop {
            if let Some(request) = take_request(&mut self.buffer)? {
                return Ok(request);
            }
            let mut chunk = [0_u8; READ_CHUNK];
            let read = match self.reader.read(&mut chunk).await {
                Ok(0) => return Err(peer_closed(self.buffer.is_empty())),
                Ok(read) => read,
                Err(error) => return Err(io_error("Socket read failed", error)),
            };
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }
}

/// Extract a complete buffered frame or return Ok(None) to read more data.
/// Reject oversized frames as soon as the length is known to avoid buffering attacker-controlled
/// sizes.
fn take_request(buffer: &mut Vec<u8>) -> Result<Option<Request>, ErrorBody> {
    if buffer.len() < 4 {
        return Ok(None);
    }
    let declared = u32::from_be_bytes([buffer[0], buffer[1], buffer[2], buffer[3]]);
    if declared > MAX_FRAME_BYTES {
        return Err(bad_request(format!(
            "Frame declares {declared} bytes, exceeding the {MAX_FRAME_BYTES}-byte limit. Fragmentation is unsupported."
        )));
    }
    let total = 4 + declared as usize;
    if buffer.len() < total {
        return Ok(None);
    }
    // decode_request checks the declared length against the actual payload.
    let request = tp_helperproto::decode_request(&buffer[..total])?;
    buffer.drain(..total);
    Ok(Some(request))
}

/// Write and flush a length-prefixed JSON response.
async fn write_response<W>(writer: &mut W, response: &Response) -> Result<(), ErrorBody>
where
    W: AsyncWrite + Unpin,
{
    let bytes = tp_helperproto::encode_response(response)?;
    writer
        .write_all(&bytes)
        .await
        .map_err(|e| io_error("Frame write failed", e))?;
    writer
        .flush()
        .await
        .map_err(|e| io_error("Frame flush failed", e))
}

/// Set socket ownership and permissions to root:admin 0660.
fn restrict_socket_permissions(path: &Path) -> Result<(), ErrorBody> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::set_permissions(path, std::fs::Permissions::from_mode(SOCKET_MODE)).map_err(|e| {
        io_error(
            format!("Could not set socket permissions: {}", path.display()),
            e,
        )
    })?;

    // Resolve the admin GID with getgrnam where possible. It is usually 80 on macOS.
    let gid = admin_gid().unwrap_or(80);
    let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| internal("Socket path contains a NUL byte"))?;
    // SAFETY: chown reads a valid null-terminated c_path. gid is a numeric value from getgrnam or
    // the constant 80.
    let rc = unsafe { libc::chown(c_path.as_ptr(), 0, gid) };
    if rc != 0 {
        return Err(io_error(
            "Could not change socket ownership",
            std::io::Error::last_os_error(),
        ));
    }
    Ok(())
}

/// Look up the admin group ID.
fn admin_gid() -> Option<libc::gid_t> {
    let name = std::ffi::CString::new("admin").ok()?;
    // SAFETY: getgrnam returns a pointer to static libc memory. Read gr_gid immediately on the same
    // thread without intervening libc calls.
    let gr = unsafe { libc::getgrnam(name.as_ptr()) };
    if gr.is_null() {
        None
    } else {
        // SAFETY: gr is non-null and remains valid at this point under getgrnam's contract.
        Some(unsafe { (*gr).gr_gid })
    }
}

fn peer_closed(clean: bool) -> ErrorBody {
    let message = if clean {
        "Peer closed the connection"
    } else {
        "Peer closed the connection before the frame was complete"
    };
    ErrorBody::new(ErrorCode::Io, message)
}

fn io_error(what: impl std::fmt::Display, error: std::io::Error) -> ErrorBody {
    ErrorBody::new(ErrorCode::Io, format!("{what}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failed reply must still leave the connection handler the session ID it needs for cleanup.
    #[tokio::test]
    async fn lost_tun_up_reply_keeps_session_for_cleanup() {
        let session = SessionRef {
            id: "session".into(),
            interface: "utun4".into(),
        };
        let args = tp_helperproto::TunUpArgs {
            physical: tp_contract::model::PhysicalUplink {
                interface: "en0".into(),
                ipv4: Some([192, 0, 2, 1].into()),
                ipv6: None,
            },
            addresses: vec![],
            mtu: 1420,
            bypass_routes: vec![],
            default_routes: vec![],
            dns_servers: vec![],
        };
        let request = Request::TunUp { args };
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .write_all(&tp_helperproto::encode_request(&request).unwrap())
            .await
            .unwrap();
        drop(client);

        let mut created = None;
        let _ = serve_requests(server, &mut created, |received| {
            assert_eq!(received, request);
            Ok(dispatch::Outcome {
                response: Response::TunUp {
                    session: session.clone(),
                },
                fd: None,
            })
        })
        .await;
        assert_eq!(created, Some(session));
    }
}
