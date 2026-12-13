//! All three sources run on one dedicated thread, including shutdown on socket EOF.
use super::{update, Uplink};
use core_foundation::{
    array::CFArray,
    base::{CFOptionFlags, CFType, TCFType},
    dictionary::CFDictionary,
    filedescriptor::{kCFFileDescriptorReadCallBack, CFFileDescriptor, CFFileDescriptorRef},
    propertylist::CFPropertyList,
    runloop::{kCFRunLoopDefaultMode, CFRunLoop},
    string::CFString,
};
use std::{cell::Cell, ffi::c_void, os::fd::AsRawFd, os::unix::net::UnixStream, rc::Rc};
use system_configuration::dynamic_store::{SCDynamicStoreBuilder, SCDynamicStoreCallBackContext};
use tokio::sync::watch;

mod power;

const GLOBAL: &str = "State:/Network/Global/IPv4";

fn value(dict: &CFDictionary, key: &str) -> Option<CFType> {
    let value = dict.find(CFString::new(key).as_CFTypeRef())?;
    // SAFETY: the dynamic store returns property lists. Retain the value while dict owns it.
    Some(unsafe { CFType::wrap_under_get_rule(*value) })
}

fn string(value: CFType) -> Option<String> {
    Some(value.downcast_into::<CFString>()?.to_string())
}

/// Combine the primary interface and router with that interface's first IPv4
/// address. Ignore tunnel and loopback interfaces to avoid observing our own VPN.
fn sample(read: impl Fn(&str) -> Option<CFPropertyList>) -> Option<Uplink> {
    let global = read(GLOBAL)?.downcast_into::<CFDictionary>()?;
    let interface = string(value(&global, "PrimaryInterface")?)?;
    if interface.starts_with("utun") || interface == "lo0" {
        return None;
    }
    let key = format!("State:/Network/Interface/{interface}/IPv4");
    let details = read(&key)?.downcast_into::<CFDictionary>()?;
    let addresses = value(&details, "Addresses")?.downcast_into::<CFArray>()?;
    // SAFETY: as above, the array owns its property list elements.
    let first = unsafe { CFType::wrap_under_get_rule(*addresses.get(0)?) };
    let uplink = Uplink {
        interface,
        router: string(value(&global, "Router")?)?.parse().ok()?,
        address: string(first)?.parse().ok()?,
    };
    (!uplink.router.is_unspecified() && !uplink.address.is_unspecified()).then_some(uplink)
}

extern "C" fn stop(_: CFFileDescriptorRef, _: CFOptionFlags, _: *mut c_void) {
    CFRunLoop::get_current().stop();
}

/// Publish a baseline after all subscriptions succeed, then process network
/// and power events on this thread until the daemon closes its socket.
pub(super) fn run(read: UnixStream, tx: watch::Sender<Option<Uplink>>) -> Result<(), &'static str> {
    let sleeping = Rc::new(Cell::new(false));
    let store = SCDynamicStoreBuilder::new("Teleport")
        .callback_context(SCDynamicStoreCallBackContext {
            info: (tx.clone(), sleeping.clone()),
            callout: |store, _, (tx, sleeping)| {
                if !sleeping.get() {
                    update(tx, sample(|key| store.get(key)));
                }
            },
        })
        .build()
        .ok_or("could not open the SystemConfiguration store")?;
    if !store.set_notification_keys(
        &CFArray::from_CFTypes(&[CFString::new(GLOBAL)]),
        &CFArray::from_CFTypes(&[CFString::new("State:/Network/Interface/[^/]+/IPv4")]),
    ) {
        return Err("could not subscribe to IPv4 changes");
    }
    let network = store
        .create_run_loop_source()
        .ok_or("could not create the network event source")?;
    // Socket EOF stays readable even if shutdown happens before the loop starts.
    let shutdown = CFFileDescriptor::new(read.as_raw_fd(), false, stop, None)
        .ok_or("could not monitor the shutdown socket")?;
    let shutdown_source = shutdown
        .to_run_loop_source(0)
        .ok_or("could not create the shutdown event source")?;

    let on_power = |event| match event {
        power::Event::Sleep => {
            // Invalidate even when the same interface, router and IP return on wake.
            sleeping.set(true);
            update(&tx, None);
        }
        power::Event::Wake if sleeping.replace(false) => {
            update(&tx, sample(|key| store.get(key)));
        }
        power::Event::Wake => {}
    };

    let run_loop = CFRunLoop::get_current();
    let mode = unsafe { kCFRunLoopDefaultMode };
    let sources = [&network, &shutdown_source];
    for source in sources {
        run_loop.add_source(source, mode);
    }
    shutdown.enable_callbacks(kCFFileDescriptorReadCallBack);
    let result = power::with_notifications(on_power, || {
        tx.send_replace(sample(|key| store.get(key)));
        CFRunLoop::run_current();
    });
    for source in sources {
        run_loop.remove_source(source, mode);
    }
    shutdown.invalidate();
    result
}

#[test]
fn reads_the_primary_ipv4_path_from_the_dynamic_store() {
    use core_foundation::propertylist::CFPropertyListSubClass;
    let global = CFDictionary::from_CFType_pairs(&[
        (CFString::new("PrimaryInterface"), CFString::new("en7")),
        (CFString::new("Router"), CFString::new("192.0.2.1")),
    ])
    .into_untyped();
    let details = CFDictionary::from_CFType_pairs(&[(
        CFString::new("Addresses"),
        CFArray::from_CFTypes(&[CFString::new("192.0.2.3")]),
    )])
    .into_untyped();
    let path = sample(|key| match key {
        "State:/Network/Global/IPv4" => Some(global.to_CFPropertyList()),
        "State:/Network/Interface/en7/IPv4" => Some(details.to_CFPropertyList()),
        _ => None,
    })
    .expect("expected a usable physical interface");
    assert_eq!(path.interface, "en7");
    assert_eq!(path.router.octets(), [192, 0, 2, 1]);
    assert_eq!(path.address.octets(), [192, 0, 2, 3]);
    assert!(sample(|_| None).is_none());
}
