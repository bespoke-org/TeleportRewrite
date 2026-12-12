//! Dispatch `tp_helperproto::Request` to `tp_macosnet`.
//!
//! # Errors and replies
//!
//! [`dispatch`] returns `Result<Outcome, ErrorBody>`.
//!
//! * `Ok(Outcome)` carries the response and optionally a descriptor (see [`Outcome::fd`]).
//! * `Err(ErrorBody)` rejects the request. [`crate::server`] wraps the error in
//!   [`tp_helperproto::Response::Error`] and writes one frame.
//!
//! Every request gets exactly one response frame. Its error, if any, has structured `code` and
//! `message` fields. Keeping errors in the result type gives the server a single place to build
//! error frames.
//!
//! # Session state
//!
//! A `std::sync::Mutex` protects the active session reference. `TunUp` sets it, `TunDown` clears it,
//! and `Status` returns it. `TakeTunFd`, `CommitRoutes` and `TunDown` require a matching
//! [`SessionRef`] so a stale request cannot alter or stop a later session.
//!
//! The handlers are synchronous. They hold the lock briefly around each call, never across `.await`.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use tp_contract::error::{bad_request, conflict, internal, not_found, ErrorBody};
use tp_helperproto::{Request, Response, SessionRef, TunUpArgs, HELPER_PROTOCOL_VERSION};
use tp_macosnet::{TunRequest, TunSession};

/// Allowed path prefixes for RestoreStale.state_dir.
/// The root helper uses the selected snapshot directory to restore system networking. Restrict it
/// to /Library/Application Support in production and /tmp for development. Compare path components
/// so sibling names with matching text cannot qualify.
pub const ALLOWED_STATE_DIR_ROOTS: &[&str] = &["/Library/Application Support", "/tmp"];

/// The helper's record of the active session.
#[derive(Debug)]
struct ActiveSession {
    session: SessionRef,
    /// Helper's copy of the utun descriptor after TakeTunFd.
    /// Keep this descriptor until TunDown. Before handoff the helper holds the only reference.
    /// After handoff, the kernel keeps the interface until both the helper and datapath close their
    /// descriptors.
    tun_fd: Option<Arc<OwnedFd>>,
}

/// In-process state for the single active TUN session.
#[derive(Debug, Default)]
pub struct State {
    active: Mutex<Option<ActiveSession>>,
}

/// State shared by connection tasks.
pub type SharedState = Arc<State>;

impl State {
    pub fn new() -> Self {
        State {
            active: Mutex::new(None),
        }
    }

    /// Read the active session for Status. A poisoned lock yields None rather than panicking the
    /// daemon.
    pub fn active_session(&self) -> Option<SessionRef> {
        match self.active.lock() {
            Ok(guard) => guard.as_ref().map(|active| active.session.clone()),
            Err(_) => None,
        }
    }

    fn set_active(&self, session: SessionRef) -> Result<(), ErrorBody> {
        let mut guard = self
            .active
            .lock()
            .map_err(|_| internal("Session lock is poisoned"))?;
        *guard = Some(ActiveSession {
            session,
            tun_fd: None,
        });
        Ok(())
    }

    /// Return NotFound for stale session IDs so a request cannot act on the wrong session.
    fn expect_active(&self, session: &SessionRef) -> Result<(), ErrorBody> {
        let guard = self
            .active
            .lock()
            .map_err(|_| internal("Session lock is poisoned"))?;
        let active = guard
            .as_ref()
            .ok_or_else(|| not_found("No active TUN session"))?;
        if active.session.id != session.id {
            return Err(not_found(format!(
                "Session ID mismatch (requested {}, active {})",
                session.id, active.session.id
            )));
        }
        Ok(())
    }

    /// The daemon saves the session ID before taking the descriptor. Until then, the socket
    /// that created the session is responsible for cleaning it up.
    pub fn discard_unclaimed(&self, session: &SessionRef) -> Result<(), ErrorBody> {
        let mut active = self
            .active
            .lock()
            .map_err(|_| internal("Session lock is poisoned"))?;
        if active
            .as_ref()
            .is_some_and(|s| s.session == *session && s.tun_fd.is_none())
        {
            Self::release(&mut active, session)?;
        }
        Ok(())
    }

    fn tun_down(&self, session: &SessionRef) -> Result<(), ErrorBody> {
        let mut active = self
            .active
            .lock()
            .map_err(|_| internal("Session lock is poisoned"))?;
        if active.as_ref().is_some_and(|s| s.session != *session) {
            return Err(not_found("TUN session ID mismatch"));
        }
        Self::release(&mut active, session)
    }

    fn release(active: &mut Option<ActiveSession>, session: &SessionRef) -> Result<(), ErrorBody> {
        tp_macosnet::tun_down(&to_macosnet(session))?;
        active.take();
        Ok(())
    }
}

/// Result of dispatching a command.
/// Only TakeTunFd returns a descriptor. The server sends the response frame first and the
/// descriptor through SCM_RIGHTS second.
#[derive(Debug)]
pub struct Outcome {
    pub response: Response,
    /// Descriptor to send via SCM_RIGHTS after the response frame.
    pub fd: Option<Arc<OwnedFd>>,
}

impl Outcome {
    fn reply(response: Response) -> Self {
        Outcome { response, fd: None }
    }
}

/// Dispatch one command to tp-macosnet.
/// The request enum is exhaustive. decode_request rejects unknown commands before dispatch.
pub fn dispatch(state: &State, request: Request) -> Result<Outcome, ErrorBody> {
    match request {
        Request::Status => Ok(Outcome::reply(Response::Status {
            version: HELPER_PROTOCOL_VERSION,
            active_session: state.active_session(),
        })),
        // Look up the physical uplink for the current default route.
        // The daemon needs the physical interface name for the direct outbound's sockopt.interface
        // before TunUp. Discovery does not change the network.
        Request::DiscoverPhysical => {
            let uplink = tp_macosnet::discover_physical()?;
            Ok(Outcome::reply(Response::PhysicalUplink {
                interface: uplink.interface,
                gateway: uplink.gateway,
            }))
        }
        Request::TunUp { args } => tun_up(state, args),
        Request::TakeTunFd { session } => take_tun_fd(state, session),
        Request::CommitRoutes { session } => {
            state.expect_active(&session)?;
            tp_macosnet::commit_routes(&to_macosnet(&session))?;
            tracing::info!(id = %session.id, "Committed default routes and DNS");
            Ok(Outcome::reply(Response::Ok))
        }
        Request::TunDown { session } => {
            state.tun_down(&session)?;
            tracing::info!(id = %session.id, "TUN session removed");
            Ok(Outcome::reply(Response::Ok))
        }
        Request::RestoreStale { state_dir } => {
            // Restore only during startup when there is no active session. Restoring the snapshot
            // during a session would leave the in-memory record pointing to a torn-down interface.
            if let Some(existing) = state.active_session() {
                return Err(conflict(format!(
                    "Cannot restore the snapshot while session {} is active on interface {}",
                    existing.id, existing.interface
                )));
            }
            let dir = validate_state_dir_str(&state_dir)?;
            let interface = tp_macosnet::restore_stale(&dir)?;
            match &interface {
                Some(name) => tracing::warn!(interface = %name, "Restored stale session"),
                None => tracing::info!("No stale session to restore"),
            }
            Ok(Outcome::reply(Response::RestoreStale { interface }))
        }
    }
}

/// Convert the TunUp wire arguments to an tp_macosnet request, create the interface, and remember
/// the session.
fn tun_up(state: &State, args: TunUpArgs) -> Result<Outcome, ErrorBody> {
    // Reject a second concurrent TUN session because it could overwrite routes needed by the first.
    if let Some(existing) = state.active_session() {
        return Err(conflict(format!(
            "Session {} is active on interface {}. Run tun_down first.",
            existing.id, existing.interface
        )));
    }

    let request = TunRequest {
        addresses: args.addresses,
        mtu: args.mtu,
        bypass_routes: args.bypass_routes,
        default_routes: args.default_routes,
        dns_servers: args.dns_servers,
    };
    let session = tp_macosnet::tun_up(&request)?;
    let session = SessionRef {
        id: session.id,
        interface: session.interface,
    };
    state.set_active(session.clone())?;
    tracing::info!(
        id = %session.id,
        interface = %session.interface,
        "TUN session created (waiting for TakeTunFd and CommitRoutes)"
    );
    Ok(Outcome::reply(Response::TunUp { session }))
}

/// Take the descriptor from tp-macosnet, retain it in helperd and expose it to the transport.
fn take_tun_fd(state: &State, session: SessionRef) -> Result<Outcome, ErrorBody> {
    let mut guard = state
        .active
        .lock()
        .map_err(|_| internal("Session lock is poisoned"))?;
    let active = guard
        .as_mut()
        .filter(|s| s.session == session)
        .ok_or_else(|| not_found("No matching active TUN session"))?;
    let fd = tp_macosnet::take_fd(&to_macosnet(&session))?;
    // SAFETY: take_fd transfers ownership. The reply keeps the descriptor open through sendmsg,
    // even if another socket requests teardown before the reply is delivered.
    let fd = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
    active.tun_fd = Some(Arc::clone(&fd));
    tracing::info!(id = %session.id, fd = fd.as_raw_fd(), "utun descriptor ready for handoff after the response frame");
    Ok(Outcome {
        response: Response::TakeTunFd { session },
        fd: Some(fd),
    })
}

/// Require an absolute RestoreStale state_dir under an allowed prefix with no parent components.
pub fn validate_state_dir(path: &Path) -> Result<(), ErrorBody> {
    if !path.is_absolute() {
        return Err(bad_request(format!(
            "state_dir must be an absolute path: {}",
            path.display()
        )));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(bad_request(format!(
            "state_dir cannot contain '..' (path traversal): {}",
            path.display()
        )));
    }
    let allowed = ALLOWED_STATE_DIR_ROOTS.iter().any(|root| {
        let root = Path::new(root);
        path == root || path.starts_with(root)
    });
    if !allowed {
        return Err(bad_request(format!(
            "state_dir {} is outside the allowed prefixes: {}",
            path.display(),
            ALLOWED_STATE_DIR_ROOTS.join(" / ")
        )));
    }
    Ok(())
}

fn validate_state_dir_str(raw: &str) -> Result<PathBuf, ErrorBody> {
    let path = PathBuf::from(raw);
    validate_state_dir(&path)?;
    Ok(path)
}

/// Convert the wire SessionRef to an tp-macosnet TunSession.
fn to_macosnet(session: &SessionRef) -> TunSession {
    TunSession {
        id: session.id.clone(),
        interface: session.interface.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// Allow valid prefixes and reject similarly named sibling paths and traversal.
    #[test]
    fn state_dir_whitelist_has_a_boundary() {
        assert!(validate_state_dir(Path::new("/Library/Application Support/Teleport")).is_ok());
        assert!(validate_state_dir(Path::new("/Library/Application Support")).is_ok());
        assert!(validate_state_dir(Path::new("/tmp/teleport-test")).is_ok());

        // Check path components so /tmpfoo cannot match /tmp.
        assert!(validate_state_dir(Path::new("/tmpfoo")).is_err());
        assert!(validate_state_dir(Path::new("/Library/Application SupportX")).is_err());
        // Reject arbitrary directories and relative paths.
        assert!(validate_state_dir(Path::new("/etc")).is_err());
        assert!(validate_state_dir(Path::new("/Users/someone")).is_err());
        assert!(validate_state_dir(Path::new("relative/path")).is_err());
        // Reject traversal even when the prefix appears valid.
        assert!(validate_state_dir(Path::new("/tmp/../etc")).is_err());
    }
}
