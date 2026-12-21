//! tp-macosnet provides macOS utun creation and teardown, address assignment, route and DNS changes, and
//! snapshot rollback.
//!
//! Only the privileged helper calls this crate (see docs/macos.md). Other platforms
//! build a stub returning Unsupported, allowing cargo test --workspace to run on Linux.

pub mod guard;
pub mod model;
#[cfg(any(target_os = "macos", test))]
mod validate;
#[cfg(target_os = "macos")]
pub use validate::validate_state_dir;

#[cfg_attr(not(target_os = "macos"), path = "stub.rs")]
mod imp;

pub use imp::{commit_routes, discover_physical, restore_stale, tun_down, tun_up};
pub use model::{Cidr, InstalledRoute, PhysicalUplink, RouteVia, Snapshot};

#[cfg(target_os = "macos")]
mod temporary_dns;
#[cfg(target_os = "macos")]
pub use temporary_dns::DnsRegistration;

#[cfg(not(target_os = "macos"))]
pub enum DnsRegistration {}
