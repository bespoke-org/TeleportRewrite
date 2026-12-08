//! macOS setup orchestrates utun, addressing, routes, DNS and snapshots in two phases.
//!
//! Section 5 specifies two phases: tun_up creates the interface, assigns addresses, installs bypass routes
//! and saves a snapshot. commit_routes then installs default routes, changes DNS and marks the session Up.
//!
//! tun_down reverses setup from the snapshot. restore_stale handles interrupted sessions.

pub(crate) mod dns;
pub(crate) mod netif;
pub(crate) mod route;
pub(crate) mod snapshot;
pub(crate) mod utun;

use std::os::fd::RawFd;
use std::path::Path;
use std::sync::Mutex;

use tp_contract::error::{bad_request, conflict, internal, not_found, ErrorBody, ErrorCode};

use crate::model::{InstalledRoute, RouteVia, SessionState, Snapshot, TunRequest, TunSession};
use crate::validate;

/// Root helper state directory for session snapshots. Session functions use this default; restore_stale
/// accepts the helper's configured state_dir.
pub(crate) const DEFAULT_STATE_DIR: &str = "/Library/Application Support/Teleport";

/// Absolute paths for external commands; no PATH lookup.
pub(crate) mod tools {
    pub const IFCONFIG: &str = "/sbin/ifconfig";
    pub const ROUTE: &str = "/sbin/route";
    pub const NETSTAT: &str = "/usr/sbin/netstat";
    pub const NETWORKSETUP: &str = "/usr/sbin/networksetup";
}

/// Execute an absolute program path with separate arguments, so GUI-provided values cannot become shell
/// syntax.
///
/// Include stderr in error detail so route::delete can recognize missing routes.
pub(crate) fn run(program: &str, args: &[String]) -> Result<String, ErrorBody> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|e| ErrorBody::new(ErrorCode::Io, format!("Failed to execute {program}: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(ErrorBody::new(
            ErrorCode::Io,
            format!("{program} failed (exit code {:?})", output.status.code()),
        )
        .with_detail(serde_json::json!({
            "program": program,
            "exit_code": output.status.code(),
            "stderr": stderr,
        })));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn run_ok(program: &str, args: &[String]) -> Result<(), ErrorBody> {
    run(program, args).map(|_| ())
}

pub(crate) fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// The helper serves one active TUN session and owns the fd between tun_up and take_fd.
struct ActiveSession {
    id: String,
    fd: Option<RawFd>,
}

static ACTIVE: Mutex<Option<ActiveSession>> = Mutex::new(None);

/// Find the physical uplink interface and optional gateway from the default route.
///
/// Run a read-only route query and propagate failures, such as a missing default route. Guessing an
/// interface name could bind direct traffic to the wrong interface.
pub(crate) fn discover_physical() -> Result<crate::model::PhysicalUplink, ErrorBody> {
    route::discover_physical()
}

pub(crate) fn tun_up(req: &TunRequest) -> Result<TunSession, ErrorBody> {
    // Only one TUN session may be active at a time.
    {
        let guard = ACTIVE.lock().map_err(|_| internal("session lock poisoned"))?;
        if guard.is_some() {
            return Err(conflict("a TUN session is already active"));
        }
    }

    let addresses = validate::parse_cidrs(&req.addresses)?;
    let bypass = validate::parse_cidrs(&req.bypass_routes)?;
    let defaults = validate::parse_cidrs(&req.default_routes)?;

    let physical = route::discover_physical()?;
    let gateway = physical
        .gateway
        .ok_or_else(|| bad_request("physical uplink has no default gateway for bypass routes"))?;

    let (fd, interface) = utun::create()?;

    // Any failure after interface creation must close the fd to destroy the utun.
    let built = (|| -> Result<Snapshot, ErrorBody> {
        for addr in &addresses {
            netif::configure_address(&interface, addr, req.mtu)?;
        }
        let mut installed = Vec::new();
        for dest in &bypass {
            let via = RouteVia::Gateway { addr: gateway };
            let replaced = route::existing_route(dest);
            route::add(dest, &via)?;
            installed.push(InstalledRoute { destination: *dest, via, replaced });
        }
        let pending: Vec<InstalledRoute> = defaults
            .iter()
            .map(|d| InstalledRoute {
                destination: *d,
                via: RouteVia::Interface { name: interface.clone() },
                replaced: None,
            })
            .collect();

        let snap = Snapshot {
            session_id: new_session_id(),
            interface: interface.clone(),
            state: SessionState::BringingUp,
            addresses,
            installed_routes: installed,
            pending_routes: pending,
            physical: Some(physical),
            dns_servers: req.dns_servers.clone(),
            dns: None,
        };
        snapshot::save(&snap, Path::new(DEFAULT_STATE_DIR))?;
        Ok(snap)
    })();

    match built {
        Ok(snap) => {
            let session = TunSession {
                id: snap.session_id.clone(),
                interface: snap.interface.clone(),
            };
            *ACTIVE.lock().map_err(|_| internal("session lock poisoned"))? = Some(ActiveSession {
                id: snap.session_id,
                fd: Some(fd),
            });
            Ok(session)
        }
        Err(e) => {
            // SAFETY: this process just created the utun fd and still owns it.
            unsafe { libc::close(fd) };
            Err(e)
        }
    }
}

pub(crate) fn take_fd(session: &TunSession) -> Result<RawFd, ErrorBody> {
    let mut guard = ACTIVE.lock().map_err(|_| internal("session lock poisoned"))?;
    let active = guard.as_mut().ok_or_else(|| not_found("no active TUN session"))?;
    if active.id != session.id {
        return Err(not_found("session ID mismatch"));
    }
    active.fd.take().ok_or_else(|| conflict("fd was already handed off"))
}

pub(crate) fn commit_routes(session: &TunSession) -> Result<(), ErrorBody> {
    {
        let guard = ACTIVE.lock().map_err(|_| internal("session lock poisoned"))?;
        let active = guard.as_ref().ok_or_else(|| not_found("no active TUN session"))?;
        if active.id != session.id {
            return Err(not_found("session ID mismatch"));
        }
    }

    let mut snap = snapshot::load(Path::new(DEFAULT_STATE_DIR))?
        .ok_or_else(|| not_found("no session snapshot"))?;

    // Install pending default routes through utun.
    let pending = std::mem::take(&mut snap.pending_routes);
    for r in &pending {
        route::add(&r.destination, &r.via)?;
    }
    snap.installed_routes.extend(pending);

    // Back up DNS before changing it.
    let backup = dns::backup()?;
    dns::set(&snap.dns_servers)?;
    snap.dns = Some(backup);

    snap.state = SessionState::Up;
    snapshot::save(&snap, Path::new(DEFAULT_STATE_DIR))?;
    Ok(())
}

pub(crate) fn tun_down(session: &TunSession) -> Result<(), ErrorBody> {
    let mut guard = ACTIVE.lock().map_err(|_| internal("session lock poisoned"))?;
    let active = guard.as_mut().ok_or_else(|| not_found("no active TUN session"))?;
    if active.id != session.id {
        return Err(not_found("session ID mismatch"));
    }

    let snap = snapshot::load(Path::new(DEFAULT_STATE_DIR))?
        .ok_or_else(|| not_found("no session snapshot"))?;

    rollback(&snap)?;
    snapshot::clear(Path::new(DEFAULT_STATE_DIR))?;

    // Close the fd to destroy the interface if take_fd has not handed it off.
    if let Some(fd) = active.fd.take() {
        // SAFETY: this process owns the fd.
        unsafe { libc::close(fd) };
    }
    *guard = None;
    Ok(())
}

pub(crate) fn restore_stale(state_dir: &Path) -> Result<Option<String>, ErrorBody> {
    let Some(snap) = snapshot::load(state_dir)? else {
        return Ok(None);
    };
    // Roll back incomplete transitions only: BringingUp, TearingDown or outstanding pending changes.
    if !snap.is_stale() {
        return Ok(None);
    }
    let interface = snap.interface.clone();
    rollback(&snap)?;
    snapshot::clear(state_dir)?;
    Ok(Some(interface))
}

/// Undo snapshot changes in reverse: DNS, routes, then interface (the caller closes its fd).
fn rollback(snap: &Snapshot) -> Result<(), ErrorBody> {
    if let Some(backup) = &snap.dns {
        dns::restore(backup)?;
    }
    for r in snap.installed_routes.iter().rev() {
        route::delete(&r.destination, &r.via)?;
        if let Some(replaced) = &r.replaced {
            route::add(&r.destination, replaced)?;
        }
    }
    Ok(())
}

fn new_session_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("sess-{ts:x}-{n:x}")
}
