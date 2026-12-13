//! All three sources run on one dedicated thread, including shutdown on socket EOF.
use super::{update, Uplink};
use core_foundation::{
    array::CFArray,
    base::{CFOptionFlags, CFType, TCFType},
    dictionary::CFDictionary,
    filedescriptor::{kCFFileDescriptorReadCallBack, CFFileDescriptor, CFFileDescriptorRef},
    propertylist::CFPropertyList,
    runloop::{kCFRunLoopDefaultMode, CFRunLoop, CFRunLoopSource, CFRunLoopSourceRef},
    string::CFString,
};
use std::{cell::Cell, ffi::c_void, os::fd::AsRawFd, os::unix::net::UnixStream, ptr, rc::Rc};
use system_configuration::dynamic_store::{
    SCDynamicStore, SCDynamicStoreBuilder, SCDynamicStoreCallBackContext,
};
use tokio::sync::watch;

const GLOBAL: &str = "State:/Network/Global/IPv4";

fn value(dict: &CFDictionary, key: &str) -> Option<CFType> {
    let value = dict.find(CFString::new(key).as_CFTypeRef())?;
    // SAFETY: the dynamic store returns property lists. Retain the value while dict owns it.
    Some(unsafe { CFType::wrap_under_get_rule(*value) })
}

fn string(value: CFType) -> Option<String> {
    Some(value.downcast_into::<CFString>()?.to_string())
}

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

// IOKit/IOMessage.h and IOKit/pwr_mgt/IOPMLib.h
const CAN_SYSTEM_SLEEP: u32 = 0xe000_0270;
const SYSTEM_WILL_SLEEP: u32 = 0xe000_0280;
const SYSTEM_HAS_POWERED_ON: u32 = 0xe000_0300;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IORegisterForSystemPower(
        context: *mut c_void,
        port: *mut *mut c_void,
        callback: unsafe extern "C" fn(*mut c_void, u32, u32, *mut c_void),
        notifier: *mut u32,
    ) -> u32;
    fn IOAllowPowerChange(connection: u32, id: isize) -> i32;
    fn IODeregisterForSystemPower(notifier: *mut u32) -> i32;
    fn IOServiceClose(connection: u32) -> i32;
    fn IONotificationPortGetRunLoopSource(port: *mut c_void) -> CFRunLoopSourceRef;
    fn IONotificationPortDestroy(port: *mut c_void);
}

#[derive(Default)]
struct PowerRegistration {
    connection: u32,
    notifier: u32,
    port: *mut c_void,
}

impl Drop for PowerRegistration {
    fn drop(&mut self) {
        // SAFETY: these are the handles returned by IORegisterForSystemPower.
        // Release the notifier before closing the connection and destroying the port.
        unsafe {
            if self.connection != 0 {
                IODeregisterForSystemPower(&mut self.notifier);
                IOServiceClose(self.connection);
            }
            if !self.port.is_null() {
                IONotificationPortDestroy(self.port);
            }
        }
    }
}

struct Observer {
    tx: watch::Sender<Option<Uplink>>,
    sleeping: Rc<Cell<bool>>,
    store: SCDynamicStore,
    connection: Cell<u32>,
}

unsafe extern "C" fn power_changed(
    context: *mut c_void,
    _: u32,
    message: u32,
    argument: *mut c_void,
) {
    // SAFETY: run keeps the observer in place until the source is removed and deregistered.
    let observer = unsafe { &*context.cast::<Observer>() };
    match message {
        CAN_SYSTEM_SLEEP | SYSTEM_WILL_SLEEP => {
            // SAFETY: these messages supply the acknowledgment ID for this connection.
            unsafe { IOAllowPowerChange(observer.connection.get(), argument as isize) };
            if message == SYSTEM_WILL_SLEEP {
                // Invalidate even when the same interface, router and IP return on wake.
                observer.sleeping.set(true);
                update(&observer.tx, None);
            }
        }
        SYSTEM_HAS_POWERED_ON if observer.sleeping.replace(false) => {
            update(&observer.tx, sample(|key| observer.store.get(key)));
        }
        _ => {}
    }
}

extern "C" fn stop(_: CFFileDescriptorRef, _: CFOptionFlags, _: *mut c_void) {
    CFRunLoop::get_current().stop();
}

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
    let shutdown = CFFileDescriptor::new(read.as_raw_fd(), false, stop, None)
        .ok_or("could not monitor the shutdown socket")?;
    let source = shutdown
        .to_run_loop_source(0)
        .ok_or("could not create the shutdown event source")?;
    let observer = Observer {
        tx,
        sleeping,
        store,
        connection: Cell::new(0),
    };
    // Declared last so deregistration always precedes dropping the callback context.
    let mut power = PowerRegistration::default();
    // SAFETY: IOKit delivers callbacks only on this thread's run loop. The observer
    // stays in place until power is dropped, including on registration failure.
    power.connection = unsafe {
        IORegisterForSystemPower(
            ptr::from_ref(&observer).cast_mut().cast(),
            &mut power.port,
            power_changed,
            &mut power.notifier,
        )
    };
    if power.connection == 0 || power.port.is_null() {
        return Err("could not register for IOKit power notifications");
    }
    observer.connection.set(power.connection);
    // SAFETY: the port owns the source. Retain it for the duration of the loop.
    let raw = unsafe { IONotificationPortGetRunLoopSource(power.port) };
    if raw.is_null() {
        return Err("could not get the IOKit power event source");
    }
    let wake = unsafe { CFRunLoopSource::wrap_under_get_rule(raw) };
    let run_loop = CFRunLoop::get_current();
    let mode = unsafe { kCFRunLoopDefaultMode };
    let sources = [&network, &source, &wake];
    for event in sources {
        run_loop.add_source(event, mode);
    }
    shutdown.enable_callbacks(kCFFileDescriptorReadCallBack);
    observer
        .tx
        .send_replace(sample(|key| observer.store.get(key)));
    CFRunLoop::run_current();
    for event in sources {
        run_loop.remove_source(event, mode);
    }
    shutdown.invalidate();
    Ok(())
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
