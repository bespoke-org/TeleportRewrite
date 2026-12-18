use std::collections::BTreeSet;
use std::net::{Ipv4Addr, Ipv6Addr};
use tokio::sync::watch;
use tp_contract::model::PhysicalUplink;

/// A local address can change without a change of interface or router.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Path<A> {
    pub router: A,
    pub addresses: BTreeSet<A>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Uplink {
    pub interface: String,
    pub ipv4: Option<Path<Ipv4Addr>>,
    pub ipv6: Option<Path<Ipv6Addr>>,
}

impl Uplink {
    pub fn routers(&self) -> PhysicalUplink {
        PhysicalUplink {
            interface: self.interface.clone(),
            ipv4: self.ipv4.as_ref().map(|p| p.router),
            ipv6: self.ipv6.as_ref().map(|p| p.router),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct Network {
    receiver: Option<watch::Receiver<Option<Uplink>>>,
    initial: bool,
}

impl Network {
    #[cfg(any(test, target_os = "macos"))]
    pub fn new(rx: watch::Receiver<Option<Uplink>>) -> Self {
        Self {
            receiver: Some(rx),
            initial: true,
        }
    }

    pub fn has_ipv4_gateway(&self) -> bool {
        self.receiver
            .as_ref()
            .is_some_and(|rx| rx.borrow().as_ref().is_some_and(|path| path.ipv4.is_some()))
    }

    pub async fn changed(&mut self) -> Option<bool> {
        let rx = self.receiver.as_mut()?;
        rx.changed().await.ok()?;
        Some(rx.borrow_and_update().is_some())
    }

    /// Recovery must match the observed path. A manual start discovers its own route,
    /// but records later changes even while startup is still in progress.
    pub async fn prepare(&mut self, recovering: bool) -> Option<Uplink> {
        let rx = self.receiver.as_mut()?;
        if recovering {
            return rx.borrow().clone();
        }
        if std::mem::take(&mut self.initial) {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), rx.changed()).await;
        } else {
            rx.mark_unchanged();
        }
        None
    }
}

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
    Network::default()
}
