//! A watch revision survives loss and return to the same uplink between two reads.
use std::net::Ipv4Addr;
use tokio::sync::watch;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Uplink {
    pub interface: String,
    pub router: Ipv4Addr,
    pub address: Ipv4Addr,
}

pub(crate) type Network = watch::Receiver<Option<Uplink>>;

#[cfg(any(test, target_os = "macos"))]
pub(crate) fn update(tx: &watch::Sender<Option<Uplink>>, uplink: Option<Uplink>) {
    tx.send_if_modified(|previous| {
        let changed = *previous != uplink;
        *previous = uplink;
        changed
    });
}

#[cfg(not(target_os = "macos"))]
pub(crate) async fn observe() -> (Network, ()) {
    (watch::channel(None).1, ())
}

#[cfg(target_os = "macos")]
pub(crate) async fn observe() -> (Network, Option<std::os::unix::net::UnixStream>) {
    use std::ffi::{c_char, c_void, CStr};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    extern "C" {
        fn tp_observe_network(
            fd: i32,
            context: *mut c_void,
            report: extern "C" fn(*mut c_void, *const c_char, u32, u32),
        );
    }

    struct Observer {
        tx: watch::Sender<Option<Uplink>>,
        first: bool,
    }

    extern "C" fn report(
        context: *mut c_void,
        interface: *const c_char,
        router: u32,
        address: u32,
    ) {
        // SAFETY: the run loop calls us synchronously on the thread owning observer.
        let observer = unsafe { &mut *context.cast::<Observer>() };
        let uplink = (!interface.is_null() && router != 0 && address != 0).then(|| Uplink {
            // SAFETY: the NSString backing this UTF-8 string lives through the callback.
            interface: unsafe { CStr::from_ptr(interface) }
                .to_string_lossy()
                .into_owned(),
            router: Ipv4Addr::from(router.to_ne_bytes()),
            address: Ipv4Addr::from(address.to_ne_bytes()),
        });
        if observer.first {
            observer.first = false;
            observer.tx.send_replace(uplink);
        } else {
            update(&observer.tx, uplink);
        }
    }

    let (tx, mut rx) = watch::channel(None);
    let monitor = UnixStream::pair().and_then(|(read, write)| {
        std::thread::Builder::new()
            .name("network".into())
            .spawn(move || {
                let mut observer = Observer { tx, first: true };
                // SAFETY: read and observer remain live until the run loop and its callbacks
                // finish. Closing the daemon's write end stops the run loop, even before start.
                unsafe { tp_observe_network(read.as_raw_fd(), (&raw mut observer).cast(), report) };
            })?;
        Ok(write)
    });
    // Establish a baseline before accepting clients. Registration failure leaves manual
    // connections available and closes the receiver, disabling the recovery branch.
    match tokio::time::timeout(std::time::Duration::from_secs(5), rx.changed()).await {
        Ok(Ok(())) => (rx, monitor.ok()),
        _ => {
            tracing::warn!("Automatic tunnel recovery unavailable");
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
