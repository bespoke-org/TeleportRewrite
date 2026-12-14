use std::net::Ipv4Addr;
use tokio::sync::watch;

/// The primary IPv4 path macOS reports for traffic outside the tunnel.
///
/// Xray binds outbound sockets to `interface`. Bypass routes send traffic
/// to the VPN server through `router`. The local `address` is part of the
/// comparison because DHCP can assign a new IP without changing either.
///
/// An uplink alone does not establish that the VPN server is reachable.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Uplink {
    pub interface: String,
    pub router: Ipv4Addr,
    pub address: Ipv4Addr,
}

/// `None` means wait for a path. A closed channel disables automatic recovery.
pub(crate) type Network = watch::Receiver<Option<Uplink>>;

/// A transition through `None` advances the watch revision even if the same
/// uplink returns before the session reads it.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn update(tx: &watch::Sender<Option<Uplink>>, uplink: Option<Uplink>) {
    tx.send_if_modified(|previous| {
        let changed = *previous != uplink;
        *previous = uplink;
        changed
    });
}

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "macos")]
pub(crate) use macos::observe;

#[cfg(not(target_os = "macos"))]
pub(crate) fn observe() -> Network {
    watch::channel(None).1
}
