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
    policy: Option<String>,
    _bundle_lock: Option<std::fs::File>,
}

/// In-process state for the single active TUN session.
#[derive(Debug)]
pub struct State {
    bundle: tp_helperproto::AppBundle,
    // Serialize mutations, but let a stopping daemon complete Status and queue
    // TunDown while a slow route or DNS change is still running.
    changes: Mutex<()>,
    active: Mutex<Option<ActiveSession>>,
}

impl State {
    pub fn new(bundle: tp_helperproto::AppBundle) -> Self {
        Self {
            bundle,
            changes: Mutex::new(()),
            active: Mutex::new(None),
        }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Option<ActiveSession>>, ErrorBody> {
        self.active
            .lock()
            .map_err(|_| internal("Session lock is poisoned"))
    }

    fn change(&self) -> Result<std::sync::MutexGuard<'_, ()>, ErrorBody> {
        self.changes
            .lock()
            .map_err(|_| internal("Network change lock is poisoned"))
    }

    /// The socket that requested TunUp owns cleanup until TakeTunFd.
    pub(super) fn discard_unclaimed(&self, session: &SessionRef) -> Result<(), ErrorBody> {
        let _change = self.change()?;
        let unclaimed = self
            .lock()?
            .as_ref()
            .is_some_and(|s| s.session == *session && !s.claimed);
        if unclaimed {
            self.release(session, network::tun_down)?;
        }
        Ok(())
    }

    fn prepare(
        &self,
        up: impl FnOnce() -> Result<(SessionRef, OwnedFd), ErrorBody>,
    ) -> Result<SessionRef, ErrorBody> {
        if self.lock()?.is_some() {
            return Err(conflict("a TUN session is already active"));
        }
        // A different daemon may be using this system helper. Acquire before creating
        // the snapshot and keep through rollback, even if the peer goes away.
        let bundle_lock = self.bundle.try_lock_shared()?;
        let (session, fd) = up()?;
        *self.lock()? = Some(ActiveSession {
            session: session.clone(),
            fd: Arc::new(fd),
            claimed: false,
            policy: None,
            _bundle_lock: bundle_lock,
        });
        Ok(session)
    }

    fn release(
        &self,
        session: &SessionRef,
        down: impl FnOnce(&SessionRef) -> Result<bool, ErrorBody>,
    ) -> Result<(), ErrorBody> {
        if self.lock()?.as_ref().is_some_and(|s| s.session != *session) {
            return Err(not_found("TUN session ID mismatch"));
        }
        let restored = down(session)?;
        let mut active = self.lock()?;
        if !restored && active.is_some() {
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
    dispatch_with(state, request, network::commit_routes, network::tun_down)
}

fn dispatch_with(
    state: &State,
    request: Request,
    commit: impl FnOnce(&SessionRef) -> Result<(), ErrorBody>,
    down: impl FnOnce(&SessionRef) -> Result<bool, ErrorBody>,
) -> Result<Outcome, ErrorBody> {
    let _change = match request {
        Request::Status | Request::DiscoverPhysical => None,
        _ => Some(state.change()?),
    };
    match request {
        Request::DiscoverPhysical => Ok(Outcome::reply(Response::PhysicalUplink(
            network::discover_physical()?,
        ))),
        Request::Status => Ok(Outcome::reply(Response::Status {
            version: HELPER_PROTOCOL_VERSION,
            active_session: state.lock()?.as_ref().map(|s| s.session.clone()),
        })),
        Request::TunUp { args, owner } => {
            #[cfg(target_os = "macos")]
            network::guard::check_owner(owner.as_deref())?;
            #[cfg(not(target_os = "macos"))]
            let _ = owner;
            let session = state.prepare(|| network::tun_up(&args))?;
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
        Request::Protect {
            session,
            owner,
            peers,
        } => {
            let mut active = state.lock()?;
            let current = active
                .as_mut()
                .filter(|s| s.session == session && s.claimed)
                .ok_or_else(|| conflict("Kill switch requires a claimed tunnel"))?;
            current.policy = Some(network::guard::protect(&owner, &session.interface, &peers)?);
            Ok(Outcome::reply(Response::Ok))
        }
        Request::CheckProtection { owner } => Ok(Outcome::reply(Response::Protection {
            active: network::guard::check(&owner)?,
        })),
        Request::AllowDirect { owner } => {
            if state.lock()?.is_some() {
                return Err(conflict("Disconnect before releasing the kill switch"));
            }
            network::guard::release(&owner)?;
            Ok(Outcome::reply(Response::Ok))
        }
        Request::CommitRoutes { session } => {
            let claimed = state
                .lock()?
                .as_ref()
                .filter(|s| s.session == session)
                .ok_or_else(|| not_found("No matching active TUN session"))?
                .claimed;
            if !claimed {
                return Err(conflict(
                    "Claim the tunnel descriptor before committing routes",
                ));
            }
            commit(&session)?;
            if let Some(policy) = state.lock()?.as_ref().and_then(|s| s.policy.as_ref()) {
                network::guard::verify(policy)?;
            }
            tracing::info!(id = %session.id, "Committed default routes and DNS");
            Ok(Outcome::reply(Response::Ok))
        }
        Request::TunDown { session } => {
            state.release(&session, down)?;
            tracing::info!(id = %session.id, "TUN session removed");
            Ok(Outcome::reply(Response::Ok))
        }
        Request::RestoreStale { state_dir } => {
            // Restore only during startup when there is no active session. Restoring the snapshot
            // during a session would leave the in-memory record pointing to a torn-down interface.
            if let Some(existing) = state.lock()?.as_ref().map(|s| &s.session) {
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
    use tp_contract::error::ErrorCode;

    fn fake_tun() -> (SessionRef, OwnedFd) {
        let session = SessionRef {
            id: "fake".into(),
            interface: "utun-example".into(),
        };
        (session, std::fs::File::open("/dev/null").unwrap().into())
    }

    fn prepared() -> (State, SessionRef) {
        let state = State::new(tp_helperproto::AppBundle::startup().unwrap().0);
        let session = state.prepare(|| Ok(fake_tun())).unwrap();
        (state, session)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bundle_lock_covers_tun_creation_and_failed_rollback() {
        use std::fs::{File, TryLockError};
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("Contents/MacOS/tp-helperd");
        let state = State::new(tp_helperproto::AppBundle::for_executable(&exe).unwrap());
        let updater = File::open(dir.path()).unwrap();
        updater.try_lock().unwrap();
        assert_eq!(
            state
                .prepare(|| panic!("started while updating"))
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
        // Sparkle waits for the menu to exit before replacing the bundle.
        use std::os::fd::AsRawFd;
        let marker = c"dev.bespoke.teleport.updating".as_ptr();
        // SAFETY: the directory is open, the name is static, and the attribute is empty.
        let result = unsafe {
            libc::fsetxattr(
                updater.as_raw_fd(),
                marker,
                std::ptr::null(),
                0,
                0,
                libc::XATTR_CREATE,
            )
        };
        assert_eq!(result, 0);
        updater.unlock().unwrap();
        assert_eq!(
            state
                .prepare(|| panic!("started during replacement"))
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
        // SAFETY: same open directory and static name as above.
        let result = unsafe { libc::fremovexattr(updater.as_raw_fd(), marker, 0) };
        assert_eq!(result, 0);
        let blocked = || assert!(matches!(updater.try_lock(), Err(TryLockError::WouldBlock)));
        let session = state
            .prepare(|| {
                blocked();
                Ok(fake_tun())
            })
            .unwrap();
        assert!(state
            .release(&session, |_| Err(internal("failed")))
            .is_err());
        blocked();
        state
            .release(&session, |_| {
                blocked();
                Ok(true)
            })
            .unwrap();
        updater.try_lock().unwrap();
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
            ErrorCode::NotFound
        );
        let request = Request::RestoreStale {
            state_dir: "invalid".into(),
        };
        assert_eq!(
            dispatch(&state, request).unwrap_err().code,
            ErrorCode::Conflict
        );
        let stale = SessionRef {
            id: "old".into(),
            ..session.clone()
        };
        assert_eq!(
            dispatch(&state, Request::TakeTunFd { session: stale })
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
        let request = Request::CommitRoutes {
            session: session.clone(),
        };
        assert_eq!(
            dispatch(&state, request).unwrap_err().code,
            ErrorCode::Conflict
        );
        assert_eq!(
            dispatch(&state, Request::Status).unwrap().response,
            Response::Status {
                version: HELPER_PROTOCOL_VERSION,
                active_session: Some(session)
            }
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn shutdown_queues_rollback_while_commit_is_blocked() {
        use std::time::Duration;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::UnixStream;
        use tp_helperproto::{encode_request, encode_response};

        let (state, session) = prepared();
        let state = Arc::new(state);
        dispatch(
            &state,
            Request::TakeTunFd {
                session: session.clone(),
            },
        )
        .unwrap();

        let (events, mut observed) = tokio::sync::mpsc::unbounded_channel();
        let (resume, blocked) = std::sync::mpsc::channel();
        let (mut startup, server) = UnixStream::pair().unwrap();
        let committing = state.clone();
        let progress = events.clone();
        let first = tokio::spawn(async move {
            crate::serve_requests(server, &mut None, move |request| {
                dispatch_with(
                    &committing,
                    request,
                    |_| {
                        progress.send("committing").unwrap();
                        blocked.recv_timeout(Duration::from_secs(10)).unwrap();
                        progress.send("committed").unwrap();
                        Ok(())
                    },
                    |_| unreachable!(),
                )
            })
            .await
        });

        let (mut cleanup, server) = UnixStream::pair().unwrap();
        let releasing = state.clone();
        let second = tokio::spawn(async move {
            crate::serve_requests(server, &mut None, move |request| {
                if matches!(request, Request::TunDown { .. }) {
                    events.send("received TunDown").unwrap();
                }
                dispatch_with(
                    &releasing,
                    request,
                    |_| unreachable!(),
                    |_| {
                        events.send("rolled back").unwrap();
                        Ok(true)
                    },
                )
            })
            .await
        });

        tokio::time::timeout(Duration::from_secs(5), async {
            let commit = Request::CommitRoutes {
                session: session.clone(),
            };
            startup
                .write_all(&encode_request(&commit).unwrap())
                .await
                .unwrap();
            assert_eq!(observed.recv().await, Some("committing"));
            drop(startup);
            cleanup
                .write_all(&encode_request(&Request::Status).unwrap())
                .await
                .unwrap();
            let expected = encode_response(&Response::Status {
                version: HELPER_PROTOCOL_VERSION,
                active_session: Some(session.clone()),
            })
            .unwrap();
            let mut frame = vec![0; expected.len()];
            cleanup.read_exact(&mut frame).await.unwrap();
            assert_eq!(frame, expected);
            cleanup
                .write_all(&encode_request(&Request::TunDown { session }).unwrap())
                .await
                .unwrap();
            assert_eq!(observed.recv().await, Some("received TunDown"));
            // The final cleanup attempt expires before the helper can reply.
            drop(cleanup);
            resume.send(()).unwrap();
            assert_eq!(observed.recv().await, Some("committed"));
            assert_eq!(observed.recv().await, Some("rolled back"));
            // Both reply sockets are closed. Only the network side effects must succeed.
            let _ = first.await.unwrap();
            let _ = second.await.unwrap();
            assert!(state.lock().unwrap().is_none());
        })
        .await
        .expect("Status and TunDown must reach the helper during commit");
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
