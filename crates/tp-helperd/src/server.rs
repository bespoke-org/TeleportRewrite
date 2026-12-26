//! macOS socket permissions and peer authentication.

use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::net::{UnixListener, UnixStream};

use tp_contract::error::{bad_request, internal, ErrorBody, ErrorCode};
use tp_helperproto::Response;

use crate::trust::{self, TrustPolicy};
use tp_helperd::{write_response, State};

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
    _state_lock: std::fs::File,
}

impl Server {
    fn lock_state(dir: &Path) -> Result<std::fs::File, ErrorBody> {
        std::fs::create_dir_all(dir)
            .map_err(|e| io_error("Could not create helper state directory", e))?;
        let file = std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(dir)
            .map_err(|e| io_error("Could not open helper state directory", e))?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => Err(tp_contract::error::conflict(
                "A network helper already owns the recovery records",
            )),
            Err(std::fs::TryLockError::Error(e)) => {
                Err(io_error("Could not lock helper state directory", e))
            }
        }
    }

    /// Refuse to replace live sockets, symlinks, directories and regular files.
    async fn bind_listener(path: &Path) -> Result<UnixListener, ErrorBody> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_socket() => {
                // Never assume a socket belongs to a crashed helper just because
                // the new launchd label is available.
                match UnixStream::connect(path).await {
                    Ok(_) => {
                        return Err(tp_contract::error::conflict(
                            "A network helper is already running",
                        ))
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {}
                    Err(e) => return Err(io_error("Could not check the helper socket", e)),
                }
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

        UnixListener::bind(path)
            .map_err(|e| io_error(format!("Could not bind {}", path.display()), e))
    }

    pub async fn bind(
        path: &Path,
        state_dir: &Path,
        policy: Arc<TrustPolicy>,
    ) -> Result<Server, ErrorBody> {
        // Serialize stale-socket removal as well as recovery. The socket
        // probe is still needed for older helpers that don't take this lock.
        let state_lock = Self::lock_state(state_dir)?;
        let listener = Self::bind_listener(path).await?;
        restrict_socket_permissions(path)?;

        Ok(Server {
            listener,
            path: path.to_path_buf(),
            policy,
            _state_lock: state_lock,
        })
    }

    /// Accept and serve connections indefinitely.
    /// Keep serving after transient accept errors such as EMFILE. Descriptor exhaustion must not
    /// stop the privileged helper.
    pub async fn serve(&self, state: Arc<State>) -> Result<(), ErrorBody> {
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
    state: Arc<State>,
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

    tp_helperd::serve_authorized(stream, &state).await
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
    use std::os::unix::fs::MetadataExt;

    #[tokio::test]
    async fn a_second_helper_cannot_claim_the_same_recovery_state_even_on_another_socket() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let state = dir.path().join("state");
        let first = Server::lock_state(&state).unwrap();
        let socket = dir.path().join("other");
        let policy = Arc::new(TrustPolicy::from_build_env());
        let result = Server::bind(&socket, &state, policy).await;
        assert!(matches!(result, Err(e) if e.code == ErrorCode::Conflict));
        assert!(!socket.exists());
        first.unlock().unwrap();
        Server::lock_state(&state).unwrap();
    }

    #[tokio::test]
    async fn only_a_stale_helper_socket_can_be_replaced() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let path = dir.path().join("helper");
        let owner = UnixListener::bind(&path).unwrap();
        let inode = std::fs::metadata(&path).unwrap().ino();
        assert_eq!(
            Server::bind_listener(&path).await.unwrap_err().code,
            ErrorCode::Conflict
        );
        assert_eq!(std::fs::metadata(&path).unwrap().ino(), inode);
        drop(owner);
        // A parallel codesign test can briefly hold inherited descriptors
        // until exec. Wait for refusal before testing the stale socket.
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while UnixStream::connect(&path).await.is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let _replacement = Server::bind_listener(&path).await.unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(Server::bind_listener(&link).await.is_err());
        assert!(link.is_symlink());
    }
}
