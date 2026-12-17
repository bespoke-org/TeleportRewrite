//! One live TUN per helper. Serialize network changes with the session they affect.
//! The socket never holds the lock while waiting for a peer.

use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;
use std::sync::{Arc, Mutex};

use tp_contract::error::{conflict, internal, not_found, ErrorBody};
use tp_helperproto::{Request, Response, SessionRef, HELPER_PROTOCOL_VERSION};
use tp_macosnet as network;

/// The helper's record of the active session.
#[derive(Debug)]
struct ActiveSession {
    session: SessionRef,
    fd: Arc<OwnedFd>,
    claimed: bool,
}

/// In-process state for the single active TUN session.
#[derive(Debug, Default)]
pub struct State {
    active: Mutex<Option<ActiveSession>>,
}

impl State {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Option<ActiveSession>>, ErrorBody> {
        self.active
            .lock()
            .map_err(|_| internal("Session lock is poisoned"))
    }

    /// The socket that requested TunUp owns cleanup until TakeTunFd.
    pub(super) fn discard_unclaimed(&self, session: &SessionRef) -> Result<(), ErrorBody> {
        let mut active = self.lock()?;
        if active
            .as_ref()
            .is_some_and(|s| s.session == *session && !s.claimed)
        {
            Self::release(&mut active, session)?;
        }
        Ok(())
    }

    fn release(active: &mut Option<ActiveSession>, session: &SessionRef) -> Result<(), ErrorBody> {
        if active.as_ref().is_some_and(|s| s.session != *session) {
            return Err(not_found("TUN session ID mismatch"));
        }
        if !network::tun_down(session)? && active.is_some() {
            return Err(not_found("no matching snapshot for the active TUN"));
        }
        active.take();
        Ok(())
    }
}

/// Result of dispatching a command.
/// Only TakeTunFd returns a descriptor. The server sends the response frame first and the
/// descriptor through SCM_RIGHTS second.
#[derive(Debug)]
pub(super) struct Outcome {
    pub response: Response,
    /// Descriptor to send via SCM_RIGHTS after the response frame.
    pub fd: Option<Arc<OwnedFd>>,
}

impl Outcome {
    fn reply(response: Response) -> Self {
        Outcome { response, fd: None }
    }
}

pub(super) fn dispatch(state: &State, request: Request) -> Result<Outcome, ErrorBody> {
    match request {
        Request::DiscoverPhysical => Ok(Outcome::reply(Response::PhysicalUplink(
            network::discover_physical()?,
        ))),
        Request::Status => Ok(Outcome::reply(Response::Status {
            version: HELPER_PROTOCOL_VERSION,
            active_session: state.lock()?.as_ref().map(|s| s.session.clone()),
        })),
        Request::TunUp { args } => {
            let mut active = state.lock()?;
            if active.is_some() {
                return Err(conflict("a TUN session is already active"));
            }
            let (session, fd) = network::tun_up(&args)?;
            *active = Some(ActiveSession {
                session: session.clone(),
                fd: Arc::new(fd),
                claimed: false,
            });
            tracing::info!(id = %session.id, interface = %session.interface, "TUN session created");
            Ok(Outcome::reply(Response::TunUp { session }))
        }
        Request::TakeTunFd { session } => {
            let mut active = state.lock()?;
            let current = active
                .as_mut()
                .filter(|s| s.session == session)
                .ok_or_else(|| not_found("No matching active TUN session"))?;
            if current.claimed {
                return Err(conflict("fd was already handed off"));
            }
            current.claimed = true;
            tracing::info!(id = %session.id, fd = current.fd.as_raw_fd(), "TUN descriptor ready for handoff");
            Ok(Outcome {
                response: Response::TakeTunFd { session },
                fd: Some(Arc::clone(&current.fd)),
            })
        }
        Request::CommitRoutes { session } => {
            let active = state.lock()?;
            let current = active
                .as_ref()
                .filter(|s| s.session == session)
                .ok_or_else(|| not_found("No matching active TUN session"))?;
            if !current.claimed {
                return Err(conflict(
                    "Claim the tunnel descriptor before committing routes",
                ));
            }
            network::commit_routes(&session)?;
            tracing::info!(id = %session.id, "Committed default routes and DNS");
            Ok(Outcome::reply(Response::Ok))
        }
        Request::TunDown { session } => {
            State::release(&mut *state.lock()?, &session)?;
            tracing::info!(id = %session.id, "TUN session removed");
            Ok(Outcome::reply(Response::Ok))
        }
        Request::RestoreStale { state_dir } => {
            // Restore only during startup when there is no active session. Restoring the snapshot
            // during a session would leave the in-memory record pointing to a torn-down interface.
            let active = state.lock()?;
            if let Some(existing) = active.as_ref().map(|s| &s.session) {
                return Err(conflict(format!(
                    "Cannot restore the snapshot while session {} is active on interface {}",
                    existing.id, existing.interface
                )));
            }
            let interface = network::restore_stale(Path::new(&state_dir))?;
            match &interface {
                Some(name) => tracing::warn!(interface = %name, "Restored stale session"),
                None => tracing::info!("No stale session to restore"),
            }
            Ok(Outcome::reply(Response::RestoreStale { interface }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared() -> (State, SessionRef) {
        let state = State::default();
        let session = SessionRef {
            id: "fake".into(),
            interface: "utun-example".into(),
        };
        let fd = OwnedFd::from(std::fs::File::open("/dev/null").unwrap());
        *state.lock().unwrap() = Some(ActiveSession {
            session: session.clone(),
            fd: Arc::new(fd),
            claimed: false,
        });
        (state, session)
    }

    #[test]
    fn stale_commands_cannot_change_a_prepared_session() {
        let (state, session) = prepared();
        let other_interface = SessionRef {
            interface: "another".into(),
            ..session.clone()
        };
        let request = Request::TunDown {
            session: other_interface,
        };
        assert_eq!(
            dispatch(&state, request).unwrap_err().code,
            tp_contract::error::ErrorCode::NotFound
        );
        let request = Request::RestoreStale {
            state_dir: "invalid".into(),
        };
        assert_eq!(
            dispatch(&state, request).unwrap_err().code,
            tp_contract::error::ErrorCode::Conflict
        );
        let stale = SessionRef {
            id: "old".into(),
            ..session.clone()
        };
        assert_eq!(
            dispatch(&state, Request::TakeTunFd { session: stale })
                .unwrap_err()
                .code,
            tp_contract::error::ErrorCode::NotFound
        );
        assert!(dispatch(
            &state,
            Request::CommitRoutes {
                session: session.clone()
            }
        )
        .is_err());
        assert_eq!(
            dispatch(&state, Request::Status).unwrap().response,
            Response::Status {
                version: HELPER_PROTOCOL_VERSION,
                active_session: Some(session)
            }
        );
    }

    #[test]
    fn handoff_is_single_use_and_keeps_the_descriptor_alive_through_send() {
        let (state, session) = prepared();
        let reply = dispatch(
            &state,
            Request::TakeTunFd {
                session: session.clone(),
            },
        )
        .unwrap();
        state.discard_unclaimed(&session).unwrap();
        assert!(dispatch(&state, Request::TakeTunFd { session }).is_err());
        state.lock().unwrap().take();
        assert!(reply.fd.unwrap().try_clone().is_ok());
    }
}
