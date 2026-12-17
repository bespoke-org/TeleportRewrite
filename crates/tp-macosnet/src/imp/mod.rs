//! macOS setup orchestrates utun, addressing, routes, DNS and snapshots in two phases.
//!
//! tun_up prepares the interface. commit_routes installs bypass routes before the default routes,
//! then applies DNS and marks the session Up.
//!
//! tun_down reverses setup from the snapshot. restore_stale handles interrupted sessions.

pub(crate) mod dns;
pub(crate) mod netif;
pub(crate) mod route;
pub(crate) mod snapshot;
pub(crate) mod utun;

use std::os::fd::{IntoRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::Mutex;

use tp_contract::error::{conflict, internal, not_found, ErrorBody, ErrorCode};

use crate::model::{
    Cidr, DnsBackup, InstalledRoute, RouteVia, SessionState, Snapshot, TunRequest, TunSession,
};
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
    checked_output(program, output)
}

fn checked_output(program: &str, output: std::process::Output) -> Result<String, ErrorBody> {
    // Both tools can report a failed routing socket write or table dump and exit zero.
    let diagnostic = matches!(program, tools::ROUTE | tools::NETSTAT) && !output.stderr.is_empty();
    if !output.status.success() || diagnostic {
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
    fd: Option<OwnedFd>,
}

static ACTIVE: Mutex<Option<ActiveSession>> = Mutex::new(None);

/// Find the physical interface and its default routers.
///
/// Run a read-only route query and propagate failures, such as a missing default route. Guessing an
/// interface name could bind direct traffic to the wrong interface.
pub fn discover_physical() -> Result<crate::model::PhysicalUplink, ErrorBody> {
    route::discover_physical()
}

/// Create the interface and save pending routes for commit.
pub fn tun_up(req: &TunRequest) -> Result<TunSession, ErrorBody> {
    let mut active = ACTIVE
        .lock()
        .map_err(|_| internal("session lock poisoned"))?;
    if active.is_some() {
        return Err(conflict("a TUN session is already active"));
    }
    // A restarted helper may still have the previous session's routes and DNS to restore.
    if snapshot::load(Path::new(DEFAULT_STATE_DIR))?.is_some() {
        return Err(conflict("The previous TUN session still needs cleanup"));
    }

    let addresses = validate::parse_cidrs(&req.addresses)?;
    let bypass = validate::parse_cidrs(&req.bypass_routes)?;
    let defaults = validate::parse_cidrs(&req.default_routes)?;

    let physical = route::discover_physical()?;
    if physical != req.physical {
        return Err(route::unavailable(ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            "The default routes changed during tunnel setup",
        )));
    }

    let (fd, interface) = utun::create()?;

    for addr in &addresses {
        netif::configure_address(&interface, addr, req.mtu)?;
    }
    let mut pending_routes = Vec::new();
    if let Some(addr) = physical.ipv4 {
        for destination in bypass.into_iter().filter(|d| d.addr.is_ipv4()) {
            pending_routes.push(InstalledRoute {
                destination,
                via: RouteVia::Gateway { addr: addr.into() },
                replaced: None,
            });
        }
    }
    let scoped = |destination, addr| InstalledRoute {
        destination,
        via: RouteVia::ScopedGateway {
            addr,
            interface: physical.interface.clone(),
        },
        replaced: None,
    };
    // Keep Xray's interface-bound sockets on the uplink before covering both defaults.
    if let Some(addr) = physical.ipv6 {
        pending_routes.push(scoped(Cidr::parse("::/0")?, addr.into()));
    }
    for destination in defaults {
        let via = RouteVia::Interface {
            name: interface.clone(),
        };
        pending_routes.push(InstalledRoute {
            destination,
            via,
            replaced: None,
        });
    }

    // The optional IPv4 probe route must be last for install_routes.
    if let Some(addr) = physical.ipv4 {
        pending_routes.push(scoped(Cidr::parse("0.0.0.0/0")?, addr.into()));
    }

    let id = new_session_id();
    let snap = Snapshot {
        session_id: id.clone(),
        interface: interface.clone(),
        state: SessionState::BringingUp,
        addresses,
        installed_routes: Vec::new(),
        pending_routes,
        physical: Some(physical),
        dns_servers: req.dns_servers.clone(),
        dns: None,
    };
    snapshot::save(&snap, Path::new(DEFAULT_STATE_DIR))?;
    *active = Some(ActiveSession {
        id: id.clone(),
        fd: Some(fd),
    });
    Ok(TunSession { id, interface })
}

/// Transfer ownership of the utun descriptor to the helper for SCM_RIGHTS handoff.
pub fn take_fd(session: &TunSession) -> Result<RawFd, ErrorBody> {
    let mut guard = ACTIVE
        .lock()
        .map_err(|_| internal("session lock poisoned"))?;
    let active = guard
        .as_mut()
        .ok_or_else(|| not_found("no active TUN session"))?;
    if active.id != session.id {
        return Err(not_found("session ID mismatch"));
    }
    active
        .fd
        .take()
        .map(OwnedFd::into_raw_fd)
        .ok_or_else(|| conflict("fd was already handed off"))
}

/// Install bypass routes, default routes and DNS, in that order.
pub fn commit_routes(session: &TunSession) -> Result<(), ErrorBody> {
    // Serialize the entire commit with teardown, including a retry from a restarted daemon.
    let guard = ACTIVE
        .lock()
        .map_err(|_| internal("session lock poisoned"))?;
    let active = guard
        .as_ref()
        .ok_or_else(|| not_found("no active TUN session"))?;
    if active.id != session.id {
        return Err(not_found("session ID mismatch"));
    }

    if active.fd.is_some() {
        return Err(conflict(
            "Claim the tunnel descriptor before committing routes",
        ));
    }
    let dir = Path::new(DEFAULT_STATE_DIR);
    let mut snap = snapshot::load(dir)?.ok_or_else(|| not_found("no session snapshot"))?;

    if snap.state == SessionState::Up {
        return Ok(());
    }

    if !snap.installed_routes.is_empty() || snap.dns.is_some() {
        return Err(conflict(
            "The interrupted route commit needs teardown before retrying",
        ));
    }
    let physical = snap
        .physical
        .as_ref()
        .ok_or_else(|| not_found("missing physical uplink in snapshot"))?;
    if snap
        .pending_routes
        .iter()
        .any(|r| r.destination.addr.is_ipv6() && r.destination.prefix == 1)
    {
        route::check_ipv6_routes(&snap.interface)?;
    }
    let backup = dns::backup(&physical.interface)?;

    install_routes(&mut snap, dir, route::existing_route, route::add)?;

    snap.dns = Some(backup.clone());
    snapshot::save(&snap, dir)?;
    dns::set(&backup.service, &snap.dns_servers)?;

    snap.state = SessionState::Up;
    snapshot::save(&snap, dir)?;
    Ok(())
}

/// Save the rollback record before the first add. A later add can fail, or the helper can exit.
fn install_routes(
    snap: &mut Snapshot,
    dir: &Path,
    existing: impl Fn(&Cidr, &RouteVia) -> Result<Option<RouteVia>, ErrorBody>,
    mut add: impl FnMut(&Cidr, &RouteVia) -> Result<(), ErrorBody>,
) -> Result<(), ErrorBody> {
    // A failed first add leaves no installed routes and consumes the pending list.
    if snap.pending_routes.is_empty() {
        return Err(conflict("No pending routes to commit"));
    }
    let optional_probe = |route: &InstalledRoute| {
        route.destination.addr.is_ipv4() && matches!(route.via, RouteVia::ScopedGateway { .. })
    };
    for route in std::mem::take(&mut snap.pending_routes) {
        match existing(&route.destination, &route.via) {
            Ok(None) => snap.installed_routes.push(route),
            Ok(Some(via)) if via == route.via => {} // Already usable and owned by someone else.
            // Leave an optional probe route alone if its ownership is uncertain.
            _ if optional_probe(&route) => {}
            Err(error) => return Err(error),
            Ok(Some(_)) => {
                // TODO: Support automatic handoff from another VPN or proxy on Connect.
                // Account for the previous client's route and DNS cleanup when it disconnects.
                return Err(conflict(format!(
                    "A different route already exists for {}",
                    route.destination
                ))
                .with_detail(serde_json::json!({ "reason": "route_conflict" })));
            }
        }
    }
    snapshot::save(snap, dir)?;
    for (index, route) in snap.installed_routes.iter().enumerate() {
        if let Err(error) = add(&route.destination, &route.via) {
            // Never claim a route installed by a concurrent network change.
            let optional = optional_probe(route);
            snap.installed_routes.truncate(index);
            snapshot::save(snap, dir)?;
            return if optional { Ok(()) } else { Err(error) };
        }
    }
    Ok(())
}

/// Undo the recorded DNS and route changes before releasing the interface.
pub fn tun_down(session: &TunSession) -> Result<(), ErrorBody> {
    tun_down_in(session, Path::new(DEFAULT_STATE_DIR))
}

fn tun_down_in(session: &TunSession, dir: &Path) -> Result<(), ErrorBody> {
    let mut active = ACTIVE
        .lock()
        .map_err(|_| internal("session lock poisoned"))?;
    if active.as_ref().is_some_and(|s| s.id != session.id) {
        return Err(not_found("session ID mismatch"));
    }
    // After helper restart there is no in-memory handle. The matching snapshot still owns rollback.
    match snapshot::load(dir)? {
        Some(snap) if snap.session_id == session.id && snap.interface == session.interface => {
            rollback(snap, dir)?;
        }
        _ if active.is_some() => return Err(not_found("no matching snapshot for the active TUN")),
        _ => return Ok(()), // Already removed, or the snapshot belongs to another session.
    }
    active.take();
    Ok(())
}

/// Recover an incomplete session at helper startup.
pub fn restore_stale(state_dir: &Path) -> Result<Option<String>, ErrorBody> {
    let Some(snap) = snapshot::load(state_dir)? else {
        return Ok(None);
    };
    // Roll back incomplete transitions only: BringingUp, TearingDown or outstanding pending changes.
    if !snap.is_stale() {
        return Ok(None);
    }
    let interface = snap.interface.clone();
    rollback(snap, state_dir)?;
    Ok(Some(interface))
}

fn rollback(snap: Snapshot, dir: &Path) -> Result<(), ErrorBody> {
    rollback_with(snap, dir, dns::restore, undo_route)
}

/// DNS and individual routes can fail independently. Attempt all of them before returning
/// the first error, and save only unfinished work so retries leave restored settings alone.
fn rollback_with(
    mut snap: Snapshot,
    dir: &Path,
    restore_dns: impl FnOnce(&DnsBackup) -> Result<(), ErrorBody>,
    mut restore_route: impl FnMut(&InstalledRoute) -> Result<(), ErrorBody>,
) -> Result<(), ErrorBody> {
    let mut failure = None;
    if let Some(backup) = &snap.dns {
        match restore_dns(backup) {
            Ok(()) => snap.dns = None,
            Err(error) => failure = Some(error),
        }
    }
    for index in (0..snap.installed_routes.len()).rev() {
        match restore_route(&snap.installed_routes[index]) {
            Ok(()) => {
                snap.installed_routes.remove(index);
            }
            Err(error) => {
                failure.get_or_insert(error);
            }
        }
    }

    if let Some(error) = failure {
        snap.state = SessionState::TearingDown;
        snapshot::save(&snap, dir)?;
        return Err(error);
    }
    snapshot::clear(dir)
}

fn undo_route(route: &InstalledRoute) -> Result<(), ErrorBody> {
    match route::existing_route(&route.destination, &route.via)? {
        Some(via) if via == route.via => route::delete(&route.destination, &route.via)?,
        Some(_) => return Ok(()), // Another route now owns this prefix.
        None => {} // Setup never reached this route, or a previous cleanup removed it.
    }
    if let Some(replaced) = &route.replaced {
        route::add(&route.destination, replaced)?;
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
