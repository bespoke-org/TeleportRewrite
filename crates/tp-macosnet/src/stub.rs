//! Non-macOS implementation returning Unsupported.
//!
//! Linux can run workspace tests against the stub. Compile for Darwin (for example aarch64-apple-darwin) to
//! check the macOS implementation.

use std::path::Path;

use tp_contract::error::{unsupported, ErrorBody};

use crate::model::{TunRequest, TunSession};

pub fn tun_up(_req: &TunRequest) -> Result<TunSession, ErrorBody> {
    Err(unsupported("TUN mode is available only on macOS"))
}

pub fn take_fd(_session: &TunSession) -> Result<std::os::fd::RawFd, ErrorBody> {
    Err(unsupported("TUN mode is available only on macOS"))
}

pub fn commit_routes(_session: &TunSession) -> Result<(), ErrorBody> {
    Err(unsupported("TUN mode is available only on macOS"))
}

pub fn tun_down(_session: &TunSession) -> Result<(), ErrorBody> {
    Err(unsupported("TUN mode is available only on macOS"))
}

pub fn restore_stale(_state_dir: &Path) -> Result<Option<String>, ErrorBody> {
    Err(unsupported("TUN mode is available only on macOS"))
}

/// Uplink discovery belongs to the macOS implementation. Return Unsupported elsewhere; callers must
/// propagate it instead of guessing an interface.
pub fn discover_physical() -> Result<crate::model::PhysicalUplink, ErrorBody> {
    Err(unsupported(
        "Physical uplink discovery is available only on macOS",
    ))
}
