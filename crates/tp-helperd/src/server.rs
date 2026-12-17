//! AF_UNIX server and connection loop.
//!
//! Authenticate once, then handle one request at a time. Always send the complete
//! TakeTunFd reply before its descriptor (see [`crate::fdpass`]).

use std::os::fd::AsRawFd;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

use tp_contract::error::{bad_request, internal, ErrorBody, ErrorCode};
use tp_contract::MAX_FRAME_BYTES;
use tp_helperproto::{Request, Response, SessionRef};

use crate::dispatch::{self, SharedState};
use crate::fdpass;
use crate::trust::{self, TrustPolicy};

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
    mut stream: UnixStream,
    created: &mut Option<SessionRef>,
    dispatch: impl Fn(Request) -> Result<dispatch::Outcome, ErrorBody>,
) -> Result<(), ErrorBody> {
    loop {
        let request = match read_request(&mut stream).await {
            Ok(request) => request,
            Err(error) => {
                // I/O errors end the connection. A malformed frame produces a protocol error
                // response before closing.
                if error.code == ErrorCode::Io {
                    tracing::debug!(error = %error, "Peer disconnected");
                } else {
                    tracing::warn!(error = %error, "Invalid helper frame. Closing connection.");
                    let _ = write_response(&mut stream, &Response::Error { error }).await;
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
                write_response(&mut stream, &outcome.response).await?;
                if let Some(fd) = outcome.fd {
                    let socket = stream.as_raw_fd();
                    fdpass::send_fd(socket, fd.as_raw_fd()).map_err(|e| {
                        io_error("Could not send utun descriptor with sendmsg(SCM_RIGHTS)", e)
                    })?;
                }
            }
            Err(error) => {
                // Return a structured error on command failure and keep the connection open for the
                // next request.
                tracing::warn!(error = %error, "Command rejected");
                write_response(&mut stream, &Response::Error { error }).await?;
            }
        }
    }
}

// Cancelling this loop drops the socket. No other task can resume a partial read.
async fn read_request(stream: &mut UnixStream) -> Result<Request, ErrorBody> {
    let mut header = [0; 4];
    stream
        .read_exact(&mut header)
        .await
        .map_err(|e| io_error("Socket read failed", e))?;
    let declared = u32::from_be_bytes(header);
    if declared > MAX_FRAME_BYTES {
        return Err(bad_request(format!(
            "Frame declares {declared} bytes, exceeding the {MAX_FRAME_BYTES}-byte limit. Fragmentation is unsupported."
        )));
    }
    let mut frame = vec![0; 4 + declared as usize];
    frame[..4].copy_from_slice(&header);
    stream
        .read_exact(&mut frame[4..])
        .await
        .map_err(|e| io_error("Socket read failed", e))?;
    tp_helperproto::decode_request(&frame)
}

async fn write_response(writer: &mut UnixStream, response: &Response) -> Result<(), ErrorBody> {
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

fn io_error(what: impl std::fmt::Display, error: std::io::Error) -> ErrorBody {
    ErrorBody::new(ErrorCode::Io, format!("{what}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn split_and_consecutive_requests_keep_their_boundaries() {
        let (mut client, server) = UnixStream::pair().unwrap();
        let mut created = None;
        let serve = serve_requests(server, &mut created, |request| {
            assert_eq!(request, Request::Status);
            Ok(dispatch::Outcome {
                response: Response::Ok,
                fd: None,
            })
        });
        let send = async {
            let frame = tp_helperproto::encode_request(&Request::Status).unwrap();
            for chunk in [&frame[..2], &frame[2..6], &frame[6..], &frame] {
                client.write_all(chunk).await.unwrap();
                tokio::task::yield_now().await;
            }
            client.shutdown().await.unwrap();
            let mut replies = Vec::new();
            client.read_to_end(&mut replies).await.unwrap();
            assert_eq!(
                replies,
                tp_helperproto::encode_response(&Response::Ok)
                    .unwrap()
                    .repeat(2)
            );
        };
        let (result, ()) = tokio::join!(serve, send);
        result.unwrap();
    }

    #[tokio::test]
    async fn incomplete_requests_close_silently_and_invalid_frames_get_one_error() {
        for (frame, incomplete) in [
            (vec![0, 0], true),
            (vec![0, 0, 0, 2, b'{'], true),
            (vec![0, 0, 0, 1, b'{'], false),
            ((MAX_FRAME_BYTES + 1).to_be_bytes().to_vec(), false),
        ] {
            let (mut client, server) = UnixStream::pair().unwrap();
            client.write_all(&frame).await.unwrap();
            client.shutdown().await.unwrap();
            serve_requests(server, &mut None, |_| panic!("unexpected dispatch"))
                .await
                .unwrap();
            let mut reply = Vec::new();
            client.read_to_end(&mut reply).await.unwrap();
            if incomplete {
                assert!(reply.is_empty());
            } else {
                let Response::Error { error } = tp_helperproto::decode_response(&reply).unwrap()
                else {
                    panic!("expected invalid request")
                };
                assert_eq!(error.code, ErrorCode::InvalidRequest);
            }
        }
    }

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
