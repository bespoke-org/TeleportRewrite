//! xt-macosnet provides macOS utun creation and teardown, address assignment, route and DNS changes, and
//! snapshot rollback.
//!
//! Only the privileged helper calls this crate (docs/architecture/ARCHITECTURE.md §1.2). Other platforms
//! build a stub returning Unsupported, allowing cargo test --workspace to run on Linux.
//!
//! Interface specified in docs/design/MACOS-APP-PLAN.md §5. Owner: macosnet (S1).

pub mod model;
#[cfg(any(target_os = "macos", test))]
mod validate;

#[cfg(target_os = "macos")]
mod imp;
#[cfg(not(target_os = "macos"))]
mod stub;

pub use model::{Cidr, InstalledRoute, PhysicalUplink, RouteVia, Snapshot, TunRequest, TunSession};

use std::os::fd::RawFd;
use std::path::Path;

use xt_contract::error::ErrorBody;

/// Create an interface, configure addresses and bypass routes, and save a snapshot. Leave default routes
/// and DNS for the commit phase.
pub fn tun_up(req: &TunRequest) -> Result<TunSession, ErrorBody> {
    #[cfg(target_os = "macos")]
    {
        imp::tun_up(req)
    }
    #[cfg(not(target_os = "macos"))]
    {
        stub::tun_up(req)
    }
}

/// Transfer the utun fd to the caller for passing to the daemon using SCM_RIGHTS.
pub fn take_fd(session: &TunSession) -> Result<RawFd, ErrorBody> {
    #[cfg(target_os = "macos")]
    {
        imp::take_fd(session)
    }
    #[cfg(not(target_os = "macos"))]
    {
        stub::take_fd(session)
    }
}

/// Install default routes and DNS. All changes must be reversible after failure.
pub fn commit_routes(session: &TunSession) -> Result<(), ErrorBody> {
    #[cfg(target_os = "macos")]
    {
        imp::commit_routes(session)
    }
    #[cfg(not(target_os = "macos"))]
    {
        stub::commit_routes(session)
    }
}

/// Undo snapshot operations in reverse order: DNS, routes, interface.
pub fn tun_down(session: &TunSession) -> Result<(), ErrorBody> {
    #[cfg(target_os = "macos")]
    {
        imp::tun_down(session)
    }
    #[cfg(not(target_os = "macos"))]
    {
        stub::tun_down(session)
    }
}

/// Recover an incomplete session left by a crash at startup.
pub fn restore_stale(state_dir: &Path) -> Result<Option<String>, ErrorBody> {
    #[cfg(target_os = "macos")]
    {
        imp::restore_stale(state_dir)
    }
    #[cfg(not(target_os = "macos"))]
    {
        stub::restore_stale(state_dir)
    }
}

/// Find the interface and optional gateway of the physical default route.
///
/// The daemon needs the uplink interface name for the Xray direct outbound's sockopt.interface and
/// settings.autoOutboundsInterface. The helper reads the route table and replies to DiscoverPhysical. If
/// lookup fails, report the error instead of binding traffic to a guessed interface.
pub fn discover_physical() -> Result<PhysicalUplink, ErrorBody> {
    #[cfg(target_os = "macos")]
    {
        imp::discover_physical()
    }
    #[cfg(not(target_os = "macos"))]
    {
        stub::discover_physical()
    }
}
