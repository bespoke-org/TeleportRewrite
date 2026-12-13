//! Local network changes that can invalidate an active tunnel.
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

/// The latest uplink, or `None` during sleep or while the path is unknown.
/// A closed channel disables automatic recovery. Manual connections still work.
pub(crate) type Network = watch::Receiver<Option<Uplink>>;

/// Ignore duplicate samples. A transition through `None` advances the watch
/// revision even if the same uplink returns before the session reads it.
#[cfg(any(test, target_os = "macos"))]
pub(crate) fn update(tx: &watch::Sender<Option<Uplink>>, uplink: Option<Uplink>) {
    tx.send_if_modified(|previous| {
        let changed = *previous != uplink;
        *previous = uplink;
        changed
    });
}

/// Platforms without an observer start with recovery disabled.
#[cfg(not(target_os = "macos"))]
pub(crate) async fn observe() -> (Network, ()) {
    (watch::channel(None).1, ())
}

#[cfg(target_os = "macos")]
mod macos;

/// Wait for the initial sample so it cannot trigger a spurious reconnect.
/// Keep the returned socket open for as long as the daemon needs notifications.
#[cfg(target_os = "macos")]
pub(crate) async fn observe() -> (Network, Option<std::os::unix::net::UnixStream>) {
    use std::os::unix::net::UnixStream;

    let (tx, mut rx) = watch::channel(None);
    let monitor = UnixStream::pair().and_then(|(read, write)| {
        std::thread::Builder::new()
            .name("network".into())
            .spawn(move || {
                if let Err(reason) = macos::run(read, tx) {
                    tracing::warn!(reason, "Automatic tunnel recovery unavailable");
                }
            })?;
        Ok(write)
    });
    // Establish a baseline before accepting clients. Registration failure leaves manual
    // connections available and closes the receiver, disabling the recovery branch.
    let monitor = match monitor {
        Ok(monitor) => monitor,
        Err(error) => {
            tracing::warn!(%error, "Could not start the network observer");
            return (watch::channel(None).1, None);
        }
    };
    match tokio::time::timeout(std::time::Duration::from_secs(5), rx.changed()).await {
        Ok(Ok(())) => (rx, Some(monitor)),
        Ok(Err(_)) => (rx, None), // The observer logged the registration error.
        Err(_) => {
            tracing::warn!("Timed out starting the network observer");
            (watch::channel(None).1, None)
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
#[tokio::test]
async fn native_observer_reports_and_stops() {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let (mut network, monitor) = observe().await;
        assert!(network.has_changed().is_ok());
        drop(monitor);
        while network.changed().await.is_ok() {}
    })
    .await
    .unwrap();
}
